//! Live widgets inside the transcript (Android runs them inline in the chat).
//!
//! gpui cannot host a WebView2, and WebView2 cannot be created inside a gpui handler (it pumps
//! Windows messages while it starts, which re-enters gpui). So each inline widget runs in a
//! borderless WebView2 window **owned by** Gestu's main window, created and driven by one host
//! thread with its own event loop. The widget card reserves a box in the transcript; every frame
//! the card reports where that box is and how much of it the transcript shows, and the host places
//! the widget window exactly over it, clipped to the visible part with a window region. Owned
//! windows minimise, hide and stack with their owner, and the host follows the main window when it
//! moves. A widget that is not drawn in a frame (scrolled away, another chat, another screen, a
//! menu open over it) is hidden.

use crate::turn_runtime::lock_recover;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::{Bounds, Pixels, Window};

use crate::live_widget::{WidgetTheme, document, host_shell, sanitize_cached};
use crate::state::UiNotification;
use crate::theme::GestuPalette;

/// Height a widget's box starts at, before the widget reports its own.
pub const DEFAULT_HEIGHT: f32 = 300.0;
/// Bounds on the box height (logical px).
const MIN_HEIGHT: f32 = 120.0;
const MAX_HEIGHT: f32 = 900.0;
/// How often the host re-checks the main window's position while widgets are shown.
const FOLLOW_INTERVAL: Duration = Duration::from_millis(33);
/// Widgets kept alive while hidden; older hidden ones are closed.
const MAX_LIVE: usize = 6;
/// Initial retry backoff after `create_widget` fails (doubles up to `FAILURE_BACKOFF_MAX`).
const FAILURE_BACKOFF_BASE: Duration = Duration::from_secs(5);
const FAILURE_BACKOFF_MAX: Duration = Duration::from_secs(60);
const MAX_FAILED_TRACKED: usize = 64;

struct FailedWidget {
    message: String,
    failed_at: Instant,
    attempts: u32,
}

/// Where one widget should be, in physical pixels relative to the owner's client area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub key: String,
    pub owner: isize,
    /// The widget's full box: x, y, width, height.
    pub rect: [i32; 4],
    /// The part of that box the transcript shows: x, y, width, height (same space as `rect`).
    pub clip: [i32; 4],
}

enum HostCmd {
    Frame(Vec<Placement>),
}

struct Pending {
    page: Arc<String>,
    token: String,
}

/// Pages built for each widget key (built on the UI thread, where the palette is known).
static PAGES: Mutex<Option<HashMap<String, Pending>>> = Mutex::new(None);
/// Heights the widgets reported, by key (logical px).
static HEIGHTS: Mutex<Option<HashMap<String, f32>>> = Mutex::new(None);
/// Failed inline widget keys with backoff + concise error messages (prevents per-frame retries).
static FAILED: Mutex<Option<HashMap<String, FailedWidget>>> = Mutex::new(None);
/// Placements reported during the frame being drawn.
static FRAME: Mutex<Vec<Placement>> = Mutex::new(Vec::new());
/// What was last sent to the host, so an unchanged frame sends nothing.
static LAST_SENT: Mutex<Vec<Placement>> = Mutex::new(Vec::new());
static HOST: OnceLock<Mutex<Option<tao::event_loop::EventLoopProxy<HostCmd>>>> = OnceLock::new();
static HOST_SPAWNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static UI_TX: OnceLock<tokio::sync::mpsc::UnboundedSender<UiNotification>> = OnceLock::new();
static DATA_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();

/// Lets reported heights trigger a redraw. Called once at startup.
pub fn set_ui_sender(tx: tokio::sync::mpsc::UnboundedSender<UiNotification>) {
    let _ = UI_TX.set(tx);
}

/// Sets the writable app data directory so WebView2 keeps its user-data folder under
/// `data_dir/webview2` instead of next to `Gestu.exe` (which fails under `Program Files`).
pub fn set_data_dir(dir: std::path::PathBuf) {
    let _ = DATA_DIR.set(dir);
}

/// Snapshot of active inline widget placements and reported heights (for diagnostics/debug).
pub fn debug_snapshot() -> serde_json::Value {
    let placements: Vec<serde_json::Value> = lock_recover(&LAST_SENT)
        .iter()
        .map(|p| {
            serde_json::json!({
                "key": p.key,
                "rect": p.rect,
                "clip": p.clip,
                "height": height_for(&p.key),
            })
        })
        .collect();
    let reported_heights: HashMap<String, f32> =
        lock_recover(&HEIGHTS).as_ref().cloned().unwrap_or_default();
    let failed_widgets: HashMap<String, String> = lock_recover(&FAILED)
        .as_ref()
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.message.clone()))
                .collect()
        })
        .unwrap_or_default();
    serde_json::json!({
        "visibleCount": placements.len(),
        "placements": placements,
        "reportedHeights": reported_heights,
        "failedWidgets": failed_widgets,
    })
}

fn failure_backoff(attempts: u32) -> Duration {
    let mult = 1u32
        .checked_shl(attempts.saturating_sub(1).min(4))
        .unwrap_or(16);
    FAILURE_BACKOFF_BASE
        .saturating_mul(mult)
        .min(FAILURE_BACKOFF_MAX)
}

fn record_failure(key: &str, message: String) {
    let clipped: String = message.trim().chars().take(200).collect();
    let msg = if clipped.is_empty() {
        "Inline WebView2 could not initialize.".to_string()
    } else {
        clipped
    };
    {
        let mut guard = lock_recover(&FAILED);
        let map = guard.get_or_insert_with(HashMap::new);
        if map.len() >= MAX_FAILED_TRACKED && !map.contains_key(key) {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, v)| v.failed_at)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        let now = Instant::now();
        map.entry(key.to_string())
            .and_modify(|e| {
                e.message = msg.clone();
                e.failed_at = now;
                e.attempts = e.attempts.saturating_add(1);
            })
            .or_insert(FailedWidget {
                message: msg,
                failed_at: now,
                attempts: 1,
            });
    }
    if let Some(tx) = UI_TX.get() {
        let _ = tx.send(UiNotification::Refresh);
    }
}

fn clear_failure(key: &str) {
    let removed = {
        let mut guard = lock_recover(&FAILED);
        guard.as_mut().and_then(|m| m.remove(key)).is_some()
    };
    if removed && let Some(tx) = UI_TX.get() {
        let _ = tx.send(UiNotification::Refresh);
    }
}

fn is_in_backoff(key: &str, now: Instant) -> bool {
    let guard = lock_recover(&FAILED);
    let Some(entry) = guard.as_ref().and_then(|m| m.get(key)) else {
        return false;
    };
    now.saturating_duration_since(entry.failed_at) < failure_backoff(entry.attempts)
}

fn failure_state(key: &str, now: Instant) -> Option<(String, bool)> {
    let guard = lock_recover(&FAILED);
    let entry = guard.as_ref()?.get(key)?;
    let in_backoff = now.saturating_duration_since(entry.failed_at) < failure_backoff(entry.attempts);
    Some((entry.message.clone(), in_backoff))
}

/// A stable key for a widget in a given realm: a theme change rebuilds the widget in its colours.
pub fn widget_key(card_id: &str, source: &str, palette: &GestuPalette) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut h);
    palette.primary.hash(&mut h);
    palette.background.hash(&mut h);
    format!("{card_id}-{:x}", h.finish())
}

/// The height to reserve for a widget's box (logical px).
pub fn height_for(key: &str) -> f32 {
    lock_recover(&HEIGHTS)
        .as_ref()
        .and_then(|m| m.get(key).copied())
        .unwrap_or(DEFAULT_HEIGHT)
        .clamp(MIN_HEIGHT, MAX_HEIGHT)
}

fn ensure_page(key: &str, source: &str, palette: &GestuPalette) {
    {
        let guard = lock_recover(&PAGES);
        if guard.as_ref().is_some_and(|m| m.contains_key(key)) {
            return;
        }
    }
    let theme = WidgetTheme::from_palette(palette);
    let widget = sanitize_cached(source);
    let token = uuid::Uuid::new_v4().simple().to_string();
    let page = host_shell(&document(&widget, &theme), &token, &theme.surface);
    let mut guard = lock_recover(&PAGES);
    let map = guard.get_or_insert_with(HashMap::new);
    if map.len() >= 24 {
        let keep: HashSet<String> = lock_recover(&LAST_SENT)
            .iter()
            .map(|p| p.key.clone())
            .collect();
        map.retain(|k, _| keep.contains(k));
    }
    map.insert(
        key.to_string(),
        Pending {
            page: Arc::new(page),
            token,
        },
    );
}

fn owner_hwnd(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// Called from the widget box's canvas while the frame is laid out: records where the box is and
/// how much of it the scrolling transcript shows.
pub fn report(
    key: &str,
    source: &str,
    palette: &GestuPalette,
    bounds: Bounds<Pixels>,
    window: &Window,
) {
    let Some(owner) = owner_hwnd(window) else {
        return;
    };
    ensure_page(key, source, palette);
    let scale = window.scale_factor();
    let mask = window.content_mask().bounds;
    let px = |v: Pixels| (f32::from(v) * scale).round() as i32;
    let rect = [
        px(bounds.origin.x),
        px(bounds.origin.y),
        px(bounds.size.width),
        px(bounds.size.height),
    ];
    let visible = bounds.intersect(&mask);
    let clip = [
        px(visible.origin.x),
        px(visible.origin.y),
        px(visible.size.width).max(0),
        px(visible.size.height).max(0),
    ];
    if clip[2] <= 0 || clip[3] <= 0 {
        return;
    }
    lock_recover(&FRAME).push(Placement {
        key: key.to_string(),
        owner,
        rect,
        clip,
    });
}

/// The widget's box in the transcript. The live widget window is placed over it each frame.
pub fn inline_area(card_id: &str, source: &str, palette: &GestuPalette) -> gpui_kit::AnyElement {
    use gpui_kit::{FontWeight, IntoElement, ParentElement, Styled, canvas, div, px};
    let key = widget_key(card_id, source, palette);
    if let Some((err_msg, in_backoff)) = failure_state(&key, Instant::now()) {
        let src = source.to_string();
        let pal = *palette;
        let retry_key = key.clone();
        let mut card = div()
            .w_full()
            .p(px(12.0))
            .rounded(px(10.0))
            .bg(crate::theme::argb_to_hsla(palette.surface_container))
            .border_1()
            .border_color(crate::theme::argb_to_hsla(palette.error).opacity(0.45))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(crate::theme::argb_to_hsla(palette.error))
                    .child("Inline widget preview unavailable"),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(16.0))
                    .text_color(crate::theme::argb_to_hsla(palette.on_background))
                    .child(err_msg),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .line_height(px(15.0))
                    .text_color(crate::theme::argb_to_hsla(palette.on_surface_variant))
                    .child("Use \"Open Live Window\" below to launch it separately."),
            );
        if !in_backoff {
            // Backoff expired: let one retry attempt happen on the host without leaving a blank box.
            card = card.child(
                canvas(
                    move |bounds, window, _cx| report(&retry_key, &src, &pal, bounds, window),
                    |_, _, _, _| {},
                )
                .w(px(1.0))
                .h(px(1.0)),
            );
        }
        return card.into_any_element();
    }
    let height = height_for(&key);
    let src = source.to_string();
    let pal = *palette;
    div()
        .w_full()
        .h(px(height))
        .bg(crate::theme::argb_to_hsla(palette.surface_container_low))
        .child(
            canvas(
                move |bounds, window, _cx| report(&key, &src, &pal, bounds, window),
                |_, _, _, _| {},
            )
            .size_full(),
        )
        .into_any_element()
}

/// Called once at the end of every frame. `suppress` hides every widget (a menu, dialog or modal
/// is open over the transcript and must not be covered).
pub fn end_frame(suppress: bool) {
    let mut frame = std::mem::take(&mut *lock_recover(&FRAME));
    if suppress {
        frame.clear();
    }
    let mut last = lock_recover(&LAST_SENT);
    if *last == frame {
        return;
    }
    if last.is_empty() && frame.is_empty() {
        return;
    }
    *last = frame.clone();
    drop(last);
    if let Some(proxy) = host_proxy() {
        let _ = proxy.send_event(HostCmd::Frame(frame));
    } else if !frame.is_empty() {
        // Host thread is still warming up asynchronously — reset LAST_SENT so the
        // Refresh triggered once the host is ready immediately delivers this frame.
        lock_recover(&LAST_SENT).clear();
    }
}

/// Non-blocking accessor for the inline-widget host event loop proxy.
/// Never blocks the GPUI UI thread on startup: spawns the host thread once and lets it
/// request a UI refresh once its event loop is ready.
fn host_proxy() -> Option<tao::event_loop::EventLoopProxy<HostCmd>> {
    let slot = HOST.get_or_init(|| Mutex::new(None));
    if let Some(proxy) = lock_recover(slot).clone() {
        return Some(proxy);
    }
    if !HOST_SPAWNED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        let spawned = std::thread::Builder::new()
            .name("gestu-inline-widgets".into())
            .spawn(run_host);
        if spawned.is_err() {
            HOST_SPAWNED.store(false, std::sync::atomic::Ordering::Release);
        }
    }
    lock_recover(slot).clone()
}

type AppliedGeometry = ([i32; 4], [i32; 4], (i32, i32));

struct Live {
    window: tao::window::Window,
    webview: wry::WebView,
    owner: isize,
    rect: [i32; 4],
    clip: [i32; 4],
    applied: Option<AppliedGeometry>,
    visible: bool,
    hidden_at: Option<Instant>,
}

fn owner_visible(owner: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    let hwnd = HWND(owner as _);
    unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
}

fn client_origin(owner: isize) -> Option<(i32, i32)> {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    if !owner_visible(owner) {
        return None;
    }
    let mut p = POINT { x: 0, y: 0 };
    let ok = unsafe { ClientToScreen(HWND(owner as _), &mut p) };
    ok.as_bool().then_some((p.x, p.y))
}

fn forward_wheel_to_owner(owner: isize, delta_y: f64) {
    use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, PostMessageW, WM_MOUSEWHEEL};
    if !delta_y.is_finite() || delta_y == 0.0 {
        return;
    }
    // Browser deltaY > 0 means scroll down; Win32 WM_MOUSEWHEEL delta < 0 means scroll down.
    let scaled = (-delta_y / 100.0 * 120.0).round();
    let delta = if scaled == 0.0 {
        if delta_y > 0.0 { -120i16 } else { 120i16 }
    } else {
        scaled.clamp(-360.0, 360.0) as i16
    };
    let mut pt = POINT { x: 0, y: 0 };
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let wparam = WPARAM(((delta as u16) as usize) << 16);
        let lparam =
            LPARAM((((pt.y as i16 as u16) as isize) << 16) | ((pt.x as i16 as u16) as isize));
        let _ = PostMessageW(Some(HWND(owner as _)), WM_MOUSEWHEEL, wparam, lparam);
    }
}

fn set_region(hwnd: isize, x: i32, y: i32, w: i32, h: i32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{CreateRectRgn, SetWindowRgn};
    unsafe {
        let rgn = CreateRectRgn(x, y, x + w, y + h);
        // The window takes ownership of the region.
        SetWindowRgn(HWND(hwnd as _), Some(rgn), true);
    }
}

fn hide_window(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
    unsafe {
        let _ = ShowWindow(HWND(hwnd as _), SW_HIDE);
    }
}

impl Live {
    /// Moves and clips the window to its box; cheap when nothing changed.
    fn place(&mut self) {
        use tao::platform::windows::WindowExtWindows;
        let Some(origin) = client_origin(self.owner) else {
            self.hide();
            return;
        };
        let [cx, cy, cw, ch] = self.clip;
        if cw <= 0 || ch <= 0 {
            self.hide();
            return;
        }
        let state = (self.rect, self.clip, origin);
        if self.applied == Some(state) && self.visible {
            return;
        }
        let [x, y, w, h] = self.rect;
        self.window
            .set_outer_position(tao::dpi::PhysicalPosition::new(origin.0 + x, origin.1 + y));
        self.window.set_inner_size(tao::dpi::PhysicalSize::new(
            w.max(1) as u32,
            h.max(1) as u32,
        ));
        let _ = self.webview.set_bounds(wry::Rect {
            position: tao::dpi::PhysicalPosition::new(0, 0).into(),
            size: tao::dpi::PhysicalSize::new(w.max(1) as u32, h.max(1) as u32).into(),
        });
        set_region(self.window.hwnd(), cx - x, cy - y, cw, ch);
        if !self.visible {
            // Show without activating: appearing in the transcript must not take keyboard focus
            // from the composer (a click inside the widget still focuses it).
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};
            let _ = self.webview.set_visible(true);
            unsafe {
                let _ = ShowWindow(HWND(self.window.hwnd() as _), SW_SHOWNOACTIVATE);
            }
            self.visible = true;
        }
        self.hidden_at = None;
        self.applied = Some(state);
    }

    fn hide(&mut self) {
        use tao::platform::windows::WindowExtWindows;
        if self.visible {
            // Raw SW_HIDE: `place()` shows the HWND via raw `ShowWindow(SW_SHOWNOACTIVATE)`,
            // so tao's cached VISIBLE flag stays false and `window.set_visible(false)` no-ops!
            let _ = self.webview.set_visible(false);
            hide_window(self.window.hwnd());
            self.visible = false;
            self.hidden_at = Some(Instant::now());
            self.applied = None;
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.hide();
    }
}

fn run_host() {
    use tao::event::{Event, StartCause};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::platform::run_return::EventLoopExtRunReturn;
    use tao::platform::windows::EventLoopBuilderExtWindows;

    let mut event_loop = EventLoopBuilder::<HostCmd>::with_user_event()
        .with_any_thread(true)
        .build();
    let slot = HOST.get_or_init(|| Mutex::new(None));
    *lock_recover(slot) = Some(event_loop.create_proxy());
    if let Some(tx) = UI_TX.get() {
        let _ = tx.send(UiNotification::Refresh);
    }

    // CRITICAL MSI FIX: Keep WebView2's user-data folder under writable `data_dir/webview2`
    // rather than next to `Gestu.exe` (which fails with Access Denied under `C:\Program Files\Gestu\`).
    let mut web_ctx = DATA_DIR.get().map(|dir| {
        let wv_dir = dir.join("webview2");
        if let Err(err) = std::fs::create_dir_all(&wv_dir) {
            tracing::warn!(
                error = %err,
                dir = %wv_dir.display(),
                "failed to create inline webview2 data directory"
            );
        }
        wry::WebContext::new(Some(wv_dir))
    });
    let mut live: HashMap<String, Live> = HashMap::new();

    event_loop.run_return(move |event, target, control_flow| {
        let any_visible = live.values().any(|l| l.visible);
        *control_flow = if any_visible {
            ControlFlow::WaitUntil(Instant::now() + FOLLOW_INTERVAL)
        } else {
            ControlFlow::Wait
        };
        match event {
            Event::UserEvent(HostCmd::Frame(list)) => {
                let shown: HashSet<String> = list.iter().map(|p| p.key.clone()).collect();
                let now = Instant::now();
                for p in list {
                    if !live.contains_key(&p.key) && !is_in_backoff(&p.key, now) {
                        match create_widget(web_ctx.as_mut(), target, &p) {
                            CreateOutcome::Ready(l) => {
                                clear_failure(&p.key);
                                live.insert(p.key.clone(), l);
                            }
                            CreateOutcome::Failed(err) => {
                                record_failure(&p.key, err);
                            }
                            CreateOutcome::MissingPage => {}
                        }
                    }
                    if let Some(l) = live.get_mut(&p.key) {
                        l.owner = p.owner;
                        l.rect = p.rect;
                        l.clip = p.clip;
                        l.place();
                    }
                }
                for (k, l) in live.iter_mut() {
                    if !shown.contains(k) {
                        l.hide();
                    }
                }
                // Keep a few hidden widgets warm for scrolling back; close the oldest beyond that.
                if live.len() > MAX_LIVE {
                    let mut hidden: Vec<(String, Instant)> = live
                        .iter()
                        .filter_map(|(k, l)| l.hidden_at.map(|t| (k.clone(), t)))
                        .collect();
                    hidden.sort_by_key(|(_, t)| *t);
                    for (k, _) in hidden.into_iter().take(live.len() - MAX_LIVE) {
                        live.remove(&k);
                    }
                }
            }
            // Follow the main window when it moves.
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                for l in live.values_mut().filter(|l| l.visible) {
                    l.place();
                }
            }
            _ => {}
        }
    });
}

enum CreateOutcome {
    Ready(Live),
    Failed(String),
    MissingPage,
}

fn create_widget(
    web_ctx: Option<&mut wry::WebContext>,
    target: &tao::event_loop::EventLoopWindowTarget<HostCmd>,
    p: &Placement,
) -> CreateOutcome {
    use tao::platform::windows::WindowBuilderExtWindows;
    let Some((page, token)) = ({
        let guard = lock_recover(&PAGES);
        guard
            .as_ref()
            .and_then(|m| m.get(&p.key))
            .map(|entry| (entry.page.clone(), entry.token.clone()))
    }) else {
        return CreateOutcome::MissingPage;
    };
    let window = match tao::window::WindowBuilder::new()
        .with_title("Gestu widget")
        .with_decorations(false)
        .with_visible(false)
        .with_focused(false)
        .with_resizable(false)
        .with_owner_window(p.owner)
        .with_skip_taskbar(true)
        .with_undecorated_shadow(false)
        .with_inner_size(tao::dpi::PhysicalSize::new(
            p.rect[2].max(1) as u32,
            p.rect[3].max(1) as u32,
        ))
        .build(target)
    {
        Ok(w) => w,
        Err(err) => {
            tracing::warn!(error = %err, key = %p.key, "failed to create inline widget host window");
            return CreateOutcome::Failed(format!("Could not create widget host window: {err}"));
        }
    };

    let key = p.key.clone();
    let owner = p.owner;
    let init = "window.__gestuHost={post:function(t,j){try{window.ipc.postMessage(String(t)+'\\n'+String(j));}catch(e){}}};";
    let builder = match web_ctx {
        Some(ctx) => wry::WebViewBuilder::new_with_web_context(ctx),
        None => wry::WebViewBuilder::new(),
    };
    let webview = match builder
        .with_html(page.as_str())
        .with_initialization_script(init)
        .with_devtools(false)
        // Do not grab keyboard focus when created; the user may be typing in the composer.
        .with_focused(false)
        .with_navigation_handler(|url| url.starts_with("about:") || url.starts_with("data:"))
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_ipc_handler(move |req| handle_ipc(&key, &token, owner, req.body()))
        .build(&window)
    {
        Ok(wv) => wv,
        Err(err) => {
            tracing::warn!(error = %err, key = %p.key, "failed to create inline widget WebView2");
            return CreateOutcome::Failed(format!("WebView2 failed to start: {err}"));
        }
    };
    CreateOutcome::Ready(Live {
        window,
        webview,
        owner: p.owner,
        rect: p.rect,
        clip: p.clip,
        applied: None,
        visible: false,
        hidden_at: None,
    })
}

/// Messages from the widget's host shell: its height, a follow-up question, a wheel scroll, or a script error.
fn handle_ipc(key: &str, token: &str, owner: isize, body: &str) {
    let Some((tok, json)) = body.split_once('\n') else {
        return;
    };
    if tok != token {
        return;
    }
    let Ok(msg) = serde_json::from_str::<serde_json::Value>(json) else {
        return;
    };
    match msg.get("t").and_then(|t| t.as_str()) {
        Some("h") => {
            let h = msg.get("v").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
            if h > 0.0 {
                let changed = {
                    let mut guard = lock_recover(&HEIGHTS);
                    let map = guard.get_or_insert_with(HashMap::new);
                    let prev = map.insert(key.to_string(), h);
                    prev.is_none_or(|p| (p - h).abs() > 1.0)
                };
                if changed && let Some(tx) = UI_TX.get() {
                    let _ = tx.send(UiNotification::Refresh);
                }
            }
        }
        Some("p") => {
            if let Some(text) = msg.get("v").and_then(|v| v.as_str())
                && !text.trim().is_empty()
            {
                crate::live_widget::send_from_widget(text);
            }
        }
        Some("e") => {
            if let Some(err) = msg.get("v").and_then(|v| v.as_str()) {
                tracing::info!(error = err, "inline widget script error");
                crate::live_widget::report_runtime_error(err);
            }
        }
        Some("w") => {
            if let Some(dy) = msg.get("v").and_then(|v| v.as_f64()) {
                forward_wheel_to_owner(owner, dy);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn palette() -> GestuPalette {
        crate::theme::palette_for(
            gestu_storage::models::ThemeMode::ALL[0],
            gestu_storage::models::CanvasBackground::default(),
            "",
            "",
            "",
            "",
            true,
        )
    }

    #[test]
    fn keys_change_with_source_and_realm() {
        let p = palette();
        let a = widget_key("card-1", "<p>a</p>", &p);
        assert_eq!(a, widget_key("card-1", "<p>a</p>", &p));
        assert_ne!(a, widget_key("card-1", "<p>b</p>", &p));
        let mut other = p.clone();
        other.primary ^= 0x0010_1010;
        assert_ne!(a, widget_key("card-1", "<p>a</p>", &other));
    }

    #[test]
    fn heights_default_and_clamp() {
        assert_eq!(height_for("never-reported"), DEFAULT_HEIGHT);
        HEIGHTS
            .lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .insert("tall".into(), 5_000.0);
        assert_eq!(height_for("tall"), MAX_HEIGHT);
    }

    #[test]
    fn an_unchanged_frame_is_not_resent() {
        let p = Placement {
            key: "k".into(),
            owner: 1,
            rect: [0, 0, 10, 10],
            clip: [0, 0, 10, 10],
        };
        *LAST_SENT.lock().unwrap() = vec![p.clone()];
        FRAME.lock().unwrap().push(p.clone());
        end_frame(false);
        assert_eq!(*LAST_SENT.lock().unwrap(), vec![p]);
        assert!(FRAME.lock().unwrap().is_empty());
    }

    #[test]
    fn failed_widgets_enter_backoff_and_clear_on_recovery() {
        let key = "test-failed-backoff-key";
        clear_failure(key);
        assert!(!is_in_backoff(key, Instant::now()));
        assert!(failure_state(key, Instant::now()).is_none());

        record_failure(key, "WebView2 runtime missing".into());
        let now = Instant::now();
        assert!(is_in_backoff(key, now));
        let (msg, in_backoff) = failure_state(key, now).expect("recorded failure");
        assert!(msg.contains("WebView2 runtime missing"));
        assert!(in_backoff);

        // Exponential backoff grows cleanly and caps at FAILURE_BACKOFF_MAX.
        assert_eq!(failure_backoff(1), Duration::from_secs(5));
        assert_eq!(failure_backoff(2), Duration::from_secs(10));
        assert_eq!(failure_backoff(3), Duration::from_secs(20));
        assert_eq!(failure_backoff(4), Duration::from_secs(40));
        assert_eq!(failure_backoff(5), FAILURE_BACKOFF_MAX);
        assert_eq!(failure_backoff(20), FAILURE_BACKOFF_MAX);

        // Once backoff elapses, is_in_backoff becomes false while the message remains visible until recovery.
        let later = now + Duration::from_secs(6);
        assert!(!is_in_backoff(key, later));
        let (_, still_backing_off) = failure_state(key, later).expect("still tracked");
        assert!(!still_backing_off);

        // Recovery clears failure state completely.
        clear_failure(key);
        assert!(failure_state(key, Instant::now()).is_none());
    }
}
