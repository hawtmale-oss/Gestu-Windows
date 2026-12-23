//! Quiet-interval human input gap guard (`inputGap`) and external window activity monitor
//! (`Recent window activity`) for cooperative background/foreground desktop automation.
//!
//! - **Quiet-interval input gap**: inspects Windows `GetLastInputInfo` with 32-bit wraparound
//!   handling and excludes Gestu's own recent `SendInput` events so consecutive agent actions
//!   incur 0ms delay while real human typing/mouse movement causes Gestu to yield cleanly.
//! - **External window activity monitor**: tracks short-lived (30s) watches on recently
//!   observed/operated windows, ignores Gestu's own actions within a 250ms grace window,
//!   and emits a one-shot reminder if physical human input interacted with a watched window.

use std::{
    collections::HashMap,
    fmt,
    sync::{
        LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::POINT,
    System::SystemInformation::GetTickCount64,
    UI::{
        Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
        WindowsAndMessaging::{GA_ROOT, GetAncestor, GetCursorPos, GetForegroundWindow, WindowFromPoint},
    },
};

/// Required quiet interval before activating/focusing a window (ms).
pub const ACTIVATE_QUIET_FOR_MS: u64 = 800;
/// Maximum wait for quiet interval before activating/focusing a window (ms).
pub const ACTIVATE_MAX_WAIT_MS: u64 = 3000;
/// Required quiet interval before sending foreground system input (`SendInput`) (ms).
pub const SYSTEM_INPUT_QUIET_FOR_MS: u64 = 400;
/// Maximum wait for quiet interval before sending foreground system input (ms).
pub const SYSTEM_INPUT_MAX_WAIT_MS: u64 = 1000;
/// Tick window around `record_agent_input_now()` treated as agent-caused in `GetLastInputInfo` (ms).
pub const AGENT_INPUT_EXCLUSION_WINDOW_MS: u64 = 120;
/// Poll step while waiting for a human input quiet interval (ms).
const INPUT_GAP_POLL_STEP_MS: u64 = 50;

/// Duration a window watch stays active before automatic expiry.
pub const WATCH_WINDOW_TTL: Duration = Duration::from_secs(30);
/// Grace window after Gestu acts on a watched window during which self-activity is ignored.
pub const AGENT_WINDOW_ACTION_GRACE: Duration = Duration::from_millis(250);
/// Maximum age of human input considered recent during boundary polling (ms).
pub const EXTERNAL_ACTIVITY_RECENT_MS: u64 = 2000;
/// Maximum number of concurrently watched windows to keep memory bounded.
const MAX_WATCHED_WINDOWS: usize = 256;

/// Policy class for quiet-interval input gating.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputGapKind {
    /// Bringing a window to the foreground (`SetForegroundWindow` / focus restore).
    Activate,
    /// Synthesizing foreground keyboard or mouse input (`SendInput`).
    SystemInput,
}

impl InputGapKind {
    /// Returns `(quiet_for_ms, max_wait_ms)` for this policy kind.
    pub const fn policy(self) -> (u64, u64) {
        match self {
            Self::Activate => (ACTIVATE_QUIET_FOR_MS, ACTIVATE_MAX_WAIT_MS),
            Self::SystemInput => (SYSTEM_INPUT_QUIET_FOR_MS, SYSTEM_INPUT_MAX_WAIT_MS),
        }
    }

    pub const fn quiet_for_ms(self) -> u64 {
        self.policy().0
    }

    pub const fn max_wait_ms(self) -> u64 {
        self.policy().1
    }
}

/// Returned when the user remained physically active past `max_wait_ms` (or interrupted control).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputGapBusy {
    pub kind: InputGapKind,
    pub quiet_ms: u64,
    pub waited_ms: u64,
}

impl fmt::Display for InputGapBusy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "USER_ACTIVE: the user is currently typing or moving the mouse ({}ms ago). Continue with background work (UIA or background:true) or wait before retrying foreground/system input.",
            self.quiet_ms
        )
    }
}

impl std::error::Error for InputGapBusy {}

static MONO_EPOCH: OnceLock<Instant> = OnceLock::new();
/// Monotonic ms since `MONO_EPOCH` plus 1 (`0` = never recorded).
static LAST_AGENT_MONO_MS_PLUS_ONE: AtomicU64 = AtomicU64::new(0);
/// `GetTickCount64()` snapshot plus 1 (`0` = never recorded).
static LAST_AGENT_TICK64_PLUS_ONE: AtomicU64 = AtomicU64::new(0);
/// Global toggle for quiet-interval input gating (enabled by default).
static INPUT_GAP_ENABLED: AtomicBool = AtomicBool::new(true);
/// Explicit override indicating this process is the elevated broker subprocess.
static IN_BROKER_PROCESS_OVERRIDE: AtomicBool = AtomicBool::new(false);

fn monotonic_now_ms() -> u64 {
    let epoch = MONO_EPOCH.get_or_init(Instant::now);
    epoch.elapsed().as_millis() as u64
}

/// Enables or disables quiet-interval input gating (defaults to `true`).
pub fn set_input_gap_enabled(enabled: bool) {
    INPUT_GAP_ENABLED.store(enabled, Ordering::Release);
}

/// Returns whether quiet-interval input gating is currently enabled.
pub fn is_input_gap_enabled() -> bool {
    INPUT_GAP_ENABLED.load(Ordering::Acquire)
}

/// Marks whether the current process is executing as the Elevated Desktop Broker subprocess.
pub fn set_in_broker_process(in_broker: bool) {
    IN_BROKER_PROCESS_OVERRIDE.store(in_broker, Ordering::Release);
}

/// Returns `true` when running inside the Elevated Desktop Broker subprocess
/// (detected either via `set_in_broker_process(true)` or the `--elevated-broker` CLI flag).
pub fn is_broker_process() -> bool {
    if IN_BROKER_PROCESS_OVERRIDE.load(Ordering::Acquire) {
        return true;
    }
    static CLI_BROKER: OnceLock<bool> = OnceLock::new();
    *CLI_BROKER.get_or_init(|| {
        std::env::args_os().any(|arg| arg == crate::elevated_broker::BROKER_ARG)
    })
}

/// Records the current timestamp as an agent-synthesized `SendInput` event so `GetLastInputInfo`
/// ticks within `AGENT_INPUT_EXCLUSION_WINDOW_MS` (~120ms) are treated as self-caused and do
/// not delay consecutive Gestu actions or trip external-activity notices.
pub fn record_agent_input_now() {
    let tick64 = unsafe { GetTickCount64() };
    let mono_ms = monotonic_now_ms();
    LAST_AGENT_TICK64_PLUS_ONE.store(tick64.saturating_add(1), Ordering::Release);
    LAST_AGENT_MONO_MS_PLUS_ONE.store(mono_ms.saturating_add(1), Ordering::Release);
}

/// Returns the monotonic ms timestamp of the most recent `record_agent_input_now()` call, if any.
pub fn last_agent_input_mono_ms() -> Option<u64> {
    let v = LAST_AGENT_MONO_MS_PLUS_ONE.load(Ordering::Acquire);
    v.checked_sub(1)
}

/// Returns the `GetTickCount64()` snapshot of the most recent `record_agent_input_now()` call, if any.
pub fn last_agent_input_tick64() -> Option<u64> {
    let v = LAST_AGENT_TICK64_PLUS_ONE.load(Ordering::Acquire);
    v.checked_sub(1)
}

/// Computes elapsed milliseconds from `older` to `newer` across 32-bit Windows tick rollover.
/// Clamps minor future clock jitter (`diff > 0x8000_0000`) to `0`.
pub fn wrapping_tick_diff_u32(newer: u32, older: u32) -> u64 {
    let diff = newer.wrapping_sub(older);
    if diff > 0x8000_0000 {
        0
    } else {
        u64::from(diff)
    }
}

/// Returns `true` if `last_input_tick32` lies within `±exclusion_window_ms` of `agent_tick32`
/// using 32-bit wrap-safe modular distance.
pub fn is_tick_within_agent_window(
    last_input_tick32: u32,
    agent_tick32: u32,
    exclusion_window_ms: u64,
) -> bool {
    let fwd = u64::from(last_input_tick32.wrapping_sub(agent_tick32));
    let bwd = u64::from(agent_tick32.wrapping_sub(last_input_tick32));
    fwd <= exclusion_window_ms || bwd <= exclusion_window_ms
}

/// Pure helper computing milliseconds since the last physical human input, returning `u64::MAX`
/// when `last_input_tick32` matches a recent agent `SendInput` within `exclusion_window_ms`.
pub fn compute_ms_since_human_input(
    now_tick64: u64,
    last_input_tick32: u32,
    last_agent_tick64: Option<u64>,
    exclusion_window_ms: u64,
) -> u64 {
    if let Some(agent_tick64) = last_agent_tick64
        && now_tick64.saturating_sub(agent_tick64) < 0x8000_0000
        && is_tick_within_agent_window(
            last_input_tick32,
            agent_tick64 as u32,
            exclusion_window_ms,
        )
    {
        return u64::MAX;
    }
    wrapping_tick_diff_u32(now_tick64 as u32, last_input_tick32)
}

fn read_last_input_tick32() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    let ok = unsafe { GetLastInputInfo(&mut info) };
    if ok.as_bool() {
        Some(info.dwTime)
    } else {
        None
    }
}

/// Returns milliseconds elapsed since the last physical human keyboard/mouse input.
/// If the most recent OS input tick falls within `AGENT_INPUT_EXCLUSION_WINDOW_MS` (~120ms)
/// of `record_agent_input_now()`, returns `u64::MAX` so consecutive Gestu actions proceed
/// with 0ms delay.
pub fn ms_since_last_human_input() -> u64 {
    let Some(last_tick32) = read_last_input_tick32() else {
        return u64::MAX;
    };
    let now_tick64 = unsafe { GetTickCount64() };
    compute_ms_since_human_input(
        now_tick64,
        last_tick32,
        last_agent_input_tick64(),
        AGENT_INPUT_EXCLUSION_WINDOW_MS,
    )
}

fn wait_for_input_gap_sync_with<FMeasure, FInterrupted>(
    kind: InputGapKind,
    quiet_for_ms: u64,
    max_wait_ms: u64,
    step_ms: u64,
    mut measure_quiet_ms: FMeasure,
    mut is_interrupted: FInterrupted,
) -> Result<(), InputGapBusy>
where
    FMeasure: FnMut() -> u64,
    FInterrupted: FnMut() -> bool,
{
    let initial_quiet = measure_quiet_ms();
    if initial_quiet >= quiet_for_ms {
        return Ok(());
    }
    if is_interrupted() {
        return Err(InputGapBusy {
            kind,
            quiet_ms: initial_quiet,
            waited_ms: 0,
        });
    }

    let started = Instant::now();
    loop {
        let waited_ms = started.elapsed().as_millis() as u64;
        let quiet_ms = measure_quiet_ms();
        if quiet_ms >= quiet_for_ms {
            return Ok(());
        }
        if is_interrupted() || waited_ms >= max_wait_ms {
            return Err(InputGapBusy {
                kind,
                quiet_ms,
                waited_ms,
            });
        }
        let remaining = max_wait_ms.saturating_sub(waited_ms);
        let sleep_ms = step_ms.min(remaining).max(1);
        std::thread::sleep(Duration::from_millis(sleep_ms));
    }
}

/// Blocks up to `kind.max_wait_ms()` (in 50ms steps) waiting for physical human input to be
/// quiet for at least `kind.quiet_for_ms()`. Returns `Ok(())` immediately if input gating is
/// disabled or the user is already quiet, and honors control interruption/emergency stop cleanly.
pub fn wait_for_input_gap(kind: InputGapKind) -> Result<(), InputGapBusy> {
    if !is_input_gap_enabled() {
        return Ok(());
    }
    let (quiet_for_ms, max_wait_ms) = kind.policy();
    wait_for_input_gap_sync_with(
        kind,
        quiet_for_ms,
        max_wait_ms,
        INPUT_GAP_POLL_STEP_MS,
        ms_since_last_human_input,
        || crate::control::check().is_err(),
    )
}

/// Async version of `wait_for_input_gap` using `tokio::time::sleep` so Tokio worker threads
/// are never blocked and task-local `control::check()` remains visible during the wait.
pub async fn wait_for_input_gap_async(kind: InputGapKind) -> Result<(), InputGapBusy> {
    if !is_input_gap_enabled() {
        return Ok(());
    }
    let (quiet_for_ms, max_wait_ms) = kind.policy();
    let initial_quiet = ms_since_last_human_input();
    if initial_quiet >= quiet_for_ms {
        return Ok(());
    }
    if crate::control::check().is_err() {
        return Err(InputGapBusy {
            kind,
            quiet_ms: initial_quiet,
            waited_ms: 0,
        });
    }

    let started = Instant::now();
    loop {
        let waited_ms = started.elapsed().as_millis() as u64;
        let quiet_ms = ms_since_last_human_input();
        if quiet_ms >= quiet_for_ms {
            return Ok(());
        }
        if crate::control::check().is_err() || waited_ms >= max_wait_ms {
            return Err(InputGapBusy {
                kind,
                quiet_ms,
                waited_ms,
            });
        }
        let remaining = max_wait_ms.saturating_sub(waited_ms);
        let sleep_ms = INPUT_GAP_POLL_STEP_MS.min(remaining).max(1);
        tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
    }
}

// ---------------------------------------------------------------------------
// External Window Activity Monitor ("Recent window activity")
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct WatchedWindow {
    title: String,
    expires_at: Instant,
    baseline_input_tick: Option<u32>,
}

#[derive(Default)]
struct WatchState {
    watched: HashMap<u64, WatchedWindow>,
    last_agent_action: HashMap<u64, Instant>,
    pending_notices: Vec<(u64, String)>,
}

impl WatchState {
    fn prune_expired(&mut self, now: Instant) {
        self.watched.retain(|_, entry| entry.expires_at > now);
        self.last_agent_action
            .retain(|_, at| now.saturating_duration_since(*at) < Duration::from_secs(60));
    }

    fn watch(
        &mut self,
        hwnd: u64,
        title: String,
        now: Instant,
        baseline_input_tick: Option<u32>,
    ) {
        if hwnd == 0 {
            return;
        }
        self.prune_expired(now);
        if !self.watched.contains_key(&hwnd) && self.watched.len() >= MAX_WATCHED_WINDOWS {
            if let Some(oldest_hwnd) = self
                .watched
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(&h, _)| h)
            {
                self.watched.remove(&oldest_hwnd);
            }
        }
        self.watched.insert(
            hwnd,
            WatchedWindow {
                title,
                expires_at: now + WATCH_WINDOW_TTL,
                baseline_input_tick,
            },
        );
    }

    fn record_agent_action(&mut self, hwnd: u64, now: Instant) {
        if hwnd == 0 {
            return;
        }
        self.last_agent_action.insert(hwnd, now);
    }

    fn check_candidates(
        &mut self,
        candidates: &[u64],
        now: Instant,
        observed_input_tick: Option<u32>,
    ) {
        self.prune_expired(now);
        for &cand in candidates {
            if cand == 0 {
                continue;
            }
            let Some(entry) = self.watched.get(&cand) else {
                continue;
            };
            // When triggered by polling `GetLastInputInfo`, require a *new* tick compared to the
            // baseline tick when the watch was registered so pre-watch human input does not fire.
            if let Some(tick) = observed_input_tick
                && entry.baseline_input_tick == Some(tick)
            {
                continue;
            }
            // Ignore activity within 250ms of Gestu's own interaction with this window.
            if self
                .last_agent_action
                .get(&cand)
                .is_some_and(|t| now.saturating_duration_since(*t) < AGENT_WINDOW_ACTION_GRACE)
            {
                continue;
            }
            if let Some(consumed) = self.watched.remove(&cand)
                && !self.pending_notices.iter().any(|(h, _)| *h == cand)
            {
                self.pending_notices.push((cand, consumed.title));
            }
        }
    }

    fn drain_notices(&mut self, now: Instant) -> Option<String> {
        self.prune_expired(now);
        if self.pending_notices.is_empty() {
            return None;
        }
        let items: Vec<String> = self
            .pending_notices
            .drain(..)
            .map(|(hwnd, title)| {
                let clean = sanitize_window_title(&title);
                format!("\"{clean}\" (hwnd=0x{hwnd:x})")
            })
            .collect();
        Some(format!(
            "External user input interacted with watched window(s): {}. Re-observe before relying on an earlier snapshot.",
            items.join(", ")
        ))
    }
}

fn sanitize_window_title(raw: &str) -> String {
    let collapsed: String = raw
        .chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' => ' ',
            '"' => '\'',
            other => other,
        })
        .collect();
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return "(untitled)".to_string();
    }
    let mut out: String = trimmed.chars().take(80).collect();
    if trimmed.chars().count() > 80 {
        out.push_str("...");
    }
    out
}

static WATCH_STATE: LazyLock<Mutex<WatchState>> = LazyLock::new(Default::default);
/// Fast atomic indicator that at least one window is currently watched so low-level hooks
/// (`WH_MOUSE_LL`) return in ~1ns with zero Win32 calls or locks when nothing is watched.
static HAS_WATCHED_WINDOWS: AtomicBool = AtomicBool::new(false);
/// Lock-free fallback slot used if `WATCH_STATE.try_lock()` is contended inside `WH_MOUSE_LL`.
static PENDING_EXT_FG_HWND: AtomicU64 = AtomicU64::new(0);
static PENDING_EXT_UNDER_HWND: AtomicU64 = AtomicU64::new(0);
static PENDING_EXT_PENDING: AtomicBool = AtomicBool::new(false);

fn watch_state() -> std::sync::MutexGuard<'static, WatchState> {
    WATCH_STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn sync_has_watched_flag(st: &WatchState) {
    HAS_WATCHED_WINDOWS.store(!st.watched.is_empty(), Ordering::Release);
}

fn stash_pending_external_hwnds(fg: u64, under: u64) {
    PENDING_EXT_FG_HWND.store(fg, Ordering::Relaxed);
    PENDING_EXT_UNDER_HWND.store(under, Ordering::Relaxed);
    PENDING_EXT_PENDING.store(true, Ordering::Release);
}

fn flush_pending_external_hwnds_locked(st: &mut WatchState, now: Instant) {
    if PENDING_EXT_PENDING.swap(false, Ordering::AcqRel) {
        let fg = PENDING_EXT_FG_HWND.load(Ordering::Relaxed);
        let under = PENDING_EXT_UNDER_HWND.load(Ordering::Relaxed);
        st.check_candidates(&[fg, under], now, None);
    }
}

fn root_hwnd_at_point(x: i32, y: i32) -> u64 {
    unsafe {
        let hwnd = WindowFromPoint(POINT { x, y });
        if hwnd.0.is_null() {
            return 0;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        if !root.0.is_null() {
            root.0 as u64
        } else {
            hwnd.0 as u64
        }
    }
}

fn current_foreground_and_cursor_hwnds() -> [u64; 2] {
    let fg = unsafe { GetForegroundWindow().0 as u64 };
    let mut pt = POINT::default();
    let under = if unsafe { GetCursorPos(&mut pt) }.is_ok() {
        root_hwnd_at_point(pt.x, pt.y)
    } else {
        0
    };
    [fg, under]
}

/// Registers or renews a 30-second external-activity watch on `hwnd` (pruning expired entries).
pub fn watch_window(hwnd: u64, title: impl Into<String>) {
    if hwnd == 0 {
        return;
    }
    poll_external_activity();
    let baseline_tick = read_last_input_tick32();
    let mut st = watch_state();
    let now = Instant::now();
    flush_pending_external_hwnds_locked(&mut st, now);
    st.watch(hwnd, title.into(), now, baseline_tick);
    sync_has_watched_flag(&st);
}

/// Records the monotonic timestamp of Gestu's own interaction with `hwnd` so Gestu never
/// triggers a false self-activity alert on its own clicks, keystrokes, or focus changes.
pub fn record_agent_window_action(hwnd: u64) {
    if hwnd == 0 {
        return;
    }
    watch_state().record_agent_action(hwnd, Instant::now());
}

/// Lightweight boundary check inspecting `GetLastInputInfo`, `GetForegroundWindow`, and the
/// root window under the physical cursor. Consumes any matching watched window whose last
/// agent action is older than 250ms and records a pending external-activity notice.
pub fn poll_external_activity() {
    if PENDING_EXT_PENDING.load(Ordering::Acquire) {
        let mut st = watch_state();
        let now = Instant::now();
        flush_pending_external_hwnds_locked(&mut st, now);
        sync_has_watched_flag(&st);
    }
    if !HAS_WATCHED_WINDOWS.load(Ordering::Acquire) {
        return;
    }
    let Some(last_tick32) = read_last_input_tick32() else {
        return;
    };
    let now_tick64 = unsafe { GetTickCount64() };
    let human_age_ms = compute_ms_since_human_input(
        now_tick64,
        last_tick32,
        last_agent_input_tick64(),
        AGENT_INPUT_EXCLUSION_WINDOW_MS,
    );
    if human_age_ms >= EXTERNAL_ACTIVITY_RECENT_MS {
        return;
    }
    let candidates = current_foreground_and_cursor_hwnds();
    let mut st = watch_state();
    let now = Instant::now();
    flush_pending_external_hwnds_locked(&mut st, now);
    st.check_candidates(&candidates, now, Some(last_tick32));
    sync_has_watched_flag(&st);
}

/// Non-blocking hook for low-level input monitors (`WH_MOUSE_LL`) when physical
/// non-injected user pointer input occurs at screen point `(x, y)`.
///
/// Never blocks on `WATCH_STATE`: exits immediately via an atomic check when no windows are
/// watched, and uses `try_lock()` with a lock-free atomic fallback slot if contended so a
/// low-level Windows mouse hook can never stall system pointer input.
pub fn notify_external_input_at_point(x: i32, y: i32) {
    if !HAS_WATCHED_WINDOWS.load(Ordering::Acquire) {
        return;
    }
    let fg = unsafe { GetForegroundWindow().0 as u64 };
    let under = root_hwnd_at_point(x, y);
    notify_external_input_hwnds_nonblocking(fg, under);
}

fn notify_external_input_hwnds_nonblocking(fg: u64, under: u64) {
    match WATCH_STATE.try_lock() {
        Ok(mut st) => {
            let now = Instant::now();
            flush_pending_external_hwnds_locked(&mut st, now);
            st.check_candidates(&[fg, under], now, None);
            sync_has_watched_flag(&st);
        }
        Err(std::sync::TryLockError::Poisoned(poisoned)) => {
            let mut st = poisoned.into_inner();
            let now = Instant::now();
            flush_pending_external_hwnds_locked(&mut st, now);
            st.check_candidates(&[fg, under], now, None);
            sync_has_watched_flag(&st);
        }
        Err(std::sync::TryLockError::WouldBlock) => {
            stash_pending_external_hwnds(fg, under);
        }
    }
}

/// Polls for external activity, drains and deduplicates pending hits, and returns a concise
/// reminder if physical human input interacted with any watched window(s).
pub fn drain_external_activity_notices() -> Option<String> {
    poll_external_activity();
    let mut st = watch_state();
    let now = Instant::now();
    flush_pending_external_hwnds_locked(&mut st, now);
    let notice = st.drain_notices(now);
    sync_has_watched_flag(&st);
    notice
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn input_gap_policies_and_busy_display_match_spec() {
        assert_eq!(InputGapKind::Activate.policy(), (800, 3000));
        assert_eq!(InputGapKind::SystemInput.policy(), (400, 1000));

        let err = InputGapBusy {
            kind: InputGapKind::SystemInput,
            quiet_ms: 125,
            waited_ms: 1000,
        };
        assert_eq!(
            err.to_string(),
            "USER_ACTIVE: the user is currently typing or moving the mouse (125ms ago). Continue with background work (UIA or background:true) or wait before retrying foreground/system input."
        );
    }

    #[test]
    fn wrapping_tick_diff_and_self_input_exclusion_handle_32bit_rollover() {
        // Normal elapsed time without agent input.
        assert_eq!(wrapping_tick_diff_u32(10_500, 10_000), 500);
        // 32-bit rollover: older near u32::MAX, newer wrapped past 0.
        assert_eq!(wrapping_tick_diff_u32(0x0000_0050, 0xFFFF_FFF0), 96);
        // Minor future clock jitter clamps cleanly to 0 rather than ~49 days.
        assert_eq!(wrapping_tick_diff_u32(10_000, 10_004), 0);

        // Self-input exclusion across 32-bit rollover (within 120ms window => u64::MAX, 0ms delay).
        let agent_tick64 = 0x0000_0000_FFFF_FFE0u64;
        let now_tick64 = 0x0000_0001_0000_0040u64;
        let last_input_tick32 = 0x0000_0020u32; // +64ms after agent_tick64 across wrap!
        assert_eq!(
            compute_ms_since_human_input(
                now_tick64,
                last_input_tick32,
                Some(agent_tick64),
                AGENT_INPUT_EXCLUSION_WINDOW_MS
            ),
            u64::MAX
        );

        // Agent recorded slightly *after* SendInput updated dwTime (backward within 120ms).
        assert_eq!(
            compute_ms_since_human_input(
                20_100,
                20_000,
                Some(20_080),
                AGENT_INPUT_EXCLUSION_WINDOW_MS
            ),
            u64::MAX
        );

        // Real human input 250ms after agent input is NOT excluded.
        assert_eq!(
            compute_ms_since_human_input(
                20_300,
                20_250,
                Some(20_000),
                AGENT_INPUT_EXCLUSION_WINDOW_MS
            ),
            50
        );

        // Stale agent tick from >24.8 days ago (> 0x8000_0000 ms) must not shadow fresh human input.
        let stale_agent = 1_000u64;
        let far_now = stale_agent + 0x1_0000_0000u64 + 30;
        assert_eq!(
            compute_ms_since_human_input(
                far_now,
                (stale_agent + 10) as u32,
                Some(stale_agent),
                AGENT_INPUT_EXCLUSION_WINDOW_MS
            ),
            20
        );
    }

    #[test]
    fn wait_for_input_gap_succeeds_immediately_when_quiet_waits_when_settling_and_errors_when_busy()
    {
        // Already quiet => immediate Ok(()), zero wait.
        let calls = AtomicUsize::new(0);
        let ok_now = wait_for_input_gap_sync_with(
            InputGapKind::SystemInput,
            400,
            200,
            10,
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                600
            },
            || false,
        );
        assert!(ok_now.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Becomes quiet on 3rd poll => Ok(()).
        let polls = AtomicUsize::new(0);
        let ok_after_settle = wait_for_input_gap_sync_with(
            InputGapKind::SystemInput,
            400,
            250,
            5,
            || {
                let n = polls.fetch_add(1, Ordering::SeqCst);
                if n < 2 { 50 } else { 450 }
            },
            || false,
        );
        assert!(ok_after_settle.is_ok());
        assert!(polls.load(Ordering::SeqCst) >= 3);

        // Continuously active past deadline => Err(InputGapBusy).
        let busy = wait_for_input_gap_sync_with(
            InputGapKind::SystemInput,
            400,
            30,
            5,
            || 25,
            || false,
        )
        .expect_err("must return InputGapBusy when human stays active");
        assert_eq!(busy.kind, InputGapKind::SystemInput);
        assert_eq!(busy.quiet_ms, 25);
        assert!(busy.waited_ms >= 30);
        assert!(busy.to_string().contains("USER_ACTIVE:"));

        // Emergency stop / user takeover aborts immediately without waiting full deadline.
        let t0 = Instant::now();
        let interrupted = wait_for_input_gap_sync_with(
            InputGapKind::Activate,
            800,
            3000,
            50,
            || 10,
            || true,
        );
        assert!(interrupted.is_err());
        assert!(
            t0.elapsed() < Duration::from_millis(200),
            "interruption must abort wait immediately"
        );
    }

    #[test]
    fn watch_window_expiry_self_exclusion_and_drain_once_dedup() {
        let mut st = WatchState::default();
        let t0 = Instant::now();

        // Register two watched windows with baseline tick 1000.
        st.watch(0x1001, "Notepad - draft.txt".into(), t0, Some(1000));
        st.watch(0x2002, "Calculator".into(), t0, Some(1000));

        // 1. Stale pre-watch tick (1000 == baseline) must NOT trigger a notice.
        st.check_candidates(&[0x1001], t0 + Duration::from_millis(300), Some(1000));
        assert!(st.drain_notices(t0 + Duration::from_millis(300)).is_none());

        // 2. Agent action on 0x1001 within 250ms grace window suppresses self-activity.
        st.record_agent_action(0x1001, t0 + Duration::from_millis(400));
        st.check_candidates(&[0x1001], t0 + Duration::from_millis(550), Some(1550));
        assert!(st.drain_notices(t0 + Duration::from_millis(550)).is_none());
        assert!(
            st.watched.contains_key(&0x1001),
            "suppressed self-activity must not consume the watch"
        );

        // 3. After 250ms grace, a new human input tick triggers & consumes 0x1001 (deduplicated).
        st.check_candidates(
            &[0x1001, 0x1001],
            t0 + Duration::from_millis(700),
            Some(1700),
        );
        assert!(
            !st.watched.contains_key(&0x1001),
            "matched watch must be consumed"
        );
        let notice = st
            .drain_notices(t0 + Duration::from_millis(700))
            .expect("expected external activity notice");
        assert!(
            notice.contains("\"Notepad - draft.txt\" (hwnd=0x1001)"),
            "unexpected notice: {notice}"
        );
        assert!(notice.contains("Re-observe before relying on an earlier snapshot."));
        // Drain-once: second drain returns None.
        assert!(st.drain_notices(t0 + Duration::from_millis(700)).is_none());

        // 4. Re-watch 0x2002 before expiry (renewal extends TTL to t0 + 50s).
        st.watch(
            0x2002,
            "Calculator".into(),
            t0 + Duration::from_secs(20),
            Some(20_000),
        );
        // At t0 + 35s, 0x2002 is still alive because renewal extended it to t0 + 50s!
        st.check_candidates(&[0x2002], t0 + Duration::from_secs(35), Some(35_000));
        let notice2 = st
            .drain_notices(t0 + Duration::from_secs(35))
            .expect("renewed watch should fire at t0+35s");
        assert!(notice2.contains("\"Calculator\" (hwnd=0x2002)"));

        // 5. Watch expiry after 30s prunes untouched entries cleanly.
        st.watch(0x3003, "Expired App".into(), t0, Some(1000));
        st.check_candidates(
            &[0x3003],
            t0 + WATCH_WINDOW_TTL + Duration::from_millis(1),
            Some(31_001),
        );
        assert!(
            st.drain_notices(t0 + WATCH_WINDOW_TTL + Duration::from_millis(1))
                .is_none(),
            "expired watch must not emit a notice"
        );
        assert!(!st.watched.contains_key(&0x3003));
    }

    #[test]
    fn input_gap_toggle_and_record_agent_input_work() {
        let prev = is_input_gap_enabled();
        set_input_gap_enabled(false);
        assert!(!is_input_gap_enabled());
        assert!(wait_for_input_gap(InputGapKind::Activate).is_ok());
        assert!(wait_for_input_gap(InputGapKind::SystemInput).is_ok());
        set_input_gap_enabled(prev);

        record_agent_input_now();
        assert!(last_agent_input_mono_ms().is_some());
        assert!(last_agent_input_tick64().is_some());
    }

    #[test]
    fn wh_mouse_ll_notification_is_nonblocking_under_mutex_contention_and_delivers_stashed_hit() {
        let synthetic_hwnd = 0xDEAD_BEEFu64;
        {
            let mut guard = watch_state();
            let now = Instant::now();
            guard.watch(
                synthetic_hwnd,
                "Contended Notepad".into(),
                now,
                Some(1234),
            );
            sync_has_watched_flag(&guard);

            // Hold WATCH_STATE lock on this thread and invoke the non-blocking hook path on
            // a separate thread. If it ever attempted a blocking lock(), this would deadlock!
            let started = Instant::now();
            let handle = std::thread::spawn(move || {
                notify_external_input_hwnds_nonblocking(0, synthetic_hwnd);
                notify_external_input_at_point(0, 0);
            });
            handle.join().expect("non-blocking hook call must not panic or deadlock");
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "WH_MOUSE_LL path must return immediately without blocking"
            );
            assert!(
                PENDING_EXT_PENDING.load(Ordering::Acquire),
                "contended hook hit should be preserved in atomic fallback slot"
            );
            // Re-stash the synthetic HWND in case notify_external_input_at_point(0, 0) overwrote
            // the fallback slot with live desktop HWNDs while still contended.
            stash_pending_external_hwnds(0, synthetic_hwnd);
        }

        // Once the lock is released, drain_external_activity_notices() flushes the stashed hit!
        let notice = drain_external_activity_notices()
            .expect("stashed external input hit must be drained after contention ends");
        assert!(
            notice.contains("Contended Notepad") && notice.contains("0xdeadbeef"),
            "unexpected drained notice: {notice}"
        );
        // Clean up any residual state.
        let mut guard = watch_state();
        guard.watched.remove(&synthetic_hwnd);
        sync_has_watched_flag(&guard);
    }
}
