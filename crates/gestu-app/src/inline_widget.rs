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

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::{Bounds, Pixels, Window};

use crate::live_widget::{WidgetTheme, document, host_shell, sanitize};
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
/// Placements reported during the frame being drawn.
static FRAME: Mutex<Vec<Placement>> = Mutex::new(Vec::new());
/// What was last sent to the host, so an unchanged frame sends nothing.
static LAST_SENT: Mutex<Vec<Placement>> = Mutex::new(Vec::new());
static HOST: OnceLock<Mutex<Option<tao::event_loop::EventLoopProxy<HostCmd>>>> = OnceLock::new();
static UI_TX: OnceLock<tokio::sync::mpsc::UnboundedSender<UiNotification>> = OnceLock::new();

/// Lets reported heights trigger a redraw. Called once at startup.
pub fn set_ui_sender(tx: tokio::sync::mpsc::UnboundedSender<UiNotification>) {
    let _ = UI_TX.set(tx);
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
    HEIGHTS
        .lock()
        .expect("heights")
        .as_ref()
        .and_then(|m| m.get(key).copied())
        .unwrap_or(DEFAULT_HEIGHT)
        .clamp(MIN_HEIGHT, MAX_HEIGHT)
}

fn ensure_page(key: &str, source: &str, palette: &GestuPalette) {
    let mut guard = PAGES.lock().expect("pages");
    let map = guard.get_or_insert_with(HashMap::new);
    if map.contains_key(key) {
        return;
    }
    let theme = WidgetTheme::from_palette(palette);
    let widget = sanitize(source);
    let token = uuid::Uuid::new_v4().simple().to_string();
    let page = host_shell(&document(&widget, &theme), &token, &theme.surface);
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
pub fn report(key: &str, source: &str, palette: &GestuPalette, bounds: Bounds<Pixels>, window: &Window) {
    let Some(owner) = owner_hwnd(window) else { return };
    ensure_page(key, source, palette);
    let scale = window.scale_factor();
    let mask = window.content_mask().bounds;
    let px = |v: Pixels| (f32::from(v) * scale).round() as i32;
    let rect = [px(bounds.origin.x), px(bounds.origin.y), px(bounds.size.width), px(bounds.size.height)];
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
    FRAME.lock().expect("frame").push(Placement {
        key: key.to_string(),
        owner,
        rect,
        clip,
    });
}

/// The widget's box in the transcript. The live widget window is placed over it each frame.
pub fn inline_area(card_id: &str, source: &str, palette: &GestuPalette) -> gpui_kit::AnyElement {
    use gpui_kit::{IntoElement, ParentElement, Styled, canvas, div, px};
    let key = widget_key(card_id, source, palette);
    let height = height_for(&key);
    let src = source.to_string();
    let pal = palette.clone();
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
    let mut frame = std::mem::take(&mut *FRAME.lock().expect("frame"));
    if suppress {
        frame.clear();
    }
    let mut last = LAST_SENT.lock().expect("last");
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
    }
}

fn host_proxy() -> Option<tao::event_loop::EventLoopProxy<HostCmd>> {
    let slot = HOST.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().expect("host");
    if guard.is_none() {
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("gestu-inline-widgets".into())
            .spawn(move || run_host(tx));
        if spawned.is_err() {
            return None;
        }
        *guard = rx.recv_timeout(Duration::from_secs(5)).ok();
    }
    guard.clone()
}

struct Live {
    window: tao::window::Window,
    webview: wry::WebView,
    owner: isize,
    rect: [i32; 4],
    clip: [i32; 4],
    applied: Option<([i32; 4], [i32; 4], (i32, i32))>,
    visible: bool,
    hidden_at: Option<Instant>,
}

fn client_origin(owner: isize) -> Option<(i32, i32)> {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    let mut p = POINT { x: 0, y: 0 };
    let ok = unsafe { ClientToScreen(HWND(owner as _), &mut p) };
    ok.as_bool().then_some((p.x, p.y))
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

impl Live {
    /// Moves and clips the window to its box; cheap when nothing changed.
    fn place(&mut self) {
        use tao::platform::windows::WindowExtWindows;
        let Some(origin) = client_origin(self.owner) else { return };
        let state = (self.rect, self.clip, origin);
        if self.applied == Some(state) && self.visible {
            return;
        }
        let [x, y, w, h] = self.rect;
        self.window
            .set_outer_position(tao::dpi::PhysicalPosition::new(origin.0 + x, origin.1 + y));
        self.window
            .set_inner_size(tao::dpi::PhysicalSize::new(w.max(1) as u32, h.max(1) as u32));
        let _ = self.webview.set_bounds(wry::Rect {
            position: tao::dpi::PhysicalPosition::new(0, 0).into(),
            size: tao::dpi::PhysicalSize::new(w.max(1) as u32, h.max(1) as u32).into(),
        });
        let [cx, cy, cw, ch] = self.clip;
        set_region(self.window.hwnd(), cx - x, cy - y, cw, ch);
        if !self.visible {
            // Show without activating: appearing in the transcript must not take keyboard focus
            // from the composer (a click inside the widget still focuses it).
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};
            unsafe {
                let _ = ShowWindow(HWND(self.window.hwnd() as _), SW_SHOWNOACTIVATE);
            }
            self.visible = true;
        }
        self.hidden_at = None;
        self.applied = Some(state);
    }

    fn hide(&mut self) {
        if self.visible {
            self.window.set_visible(false);
            self.visible = false;
            self.hidden_at = Some(Instant::now());
            self.applied = None;
        }
    }
}

fn run_host(ready: std::sync::mpsc::Sender<tao::event_loop::EventLoopProxy<HostCmd>>) {
    use tao::event::{Event, StartCause};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::platform::run_return::EventLoopExtRunReturn;
    use tao::platform::windows::EventLoopBuilderExtWindows;

    let mut event_loop = EventLoopBuilder::<HostCmd>::with_user_event()
        .with_any_thread(true)
        .build();
    let _ = ready.send(event_loop.create_proxy());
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
                for p in list {
                    if !live.contains_key(&p.key)
                        && let Some(l) = create_widget(target, &p)
                    {
                        live.insert(p.key.clone(), l);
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

fn create_widget(
    target: &tao::event_loop::EventLoopWindowTarget<HostCmd>,
    p: &Placement,
) -> Option<Live> {
    use tao::platform::windows::WindowBuilderExtWindows;
    let (page, token) = {
        let guard = PAGES.lock().expect("pages");
        let entry = guard.as_ref()?.get(&p.key)?;
        (entry.page.clone(), entry.token.clone())
    };
    let window = tao::window::WindowBuilder::new()
        .with_title("Gestu widget")
        .with_decorations(false)
        .with_visible(false)
        .with_focused(false)
        .with_resizable(false)
        .with_owner_window(p.owner)
        .with_skip_taskbar(true)
        .with_undecorated_shadow(false)
        .with_inner_size(tao::dpi::PhysicalSize::new(p.rect[2].max(1) as u32, p.rect[3].max(1) as u32))
        .build(target)
        .ok()?;

    let key = p.key.clone();
    let init = "window.__gestuHost={post:function(t,j){try{window.ipc.postMessage(String(t)+'\\n'+String(j));}catch(e){}}};";
    let webview = wry::WebViewBuilder::new()
        .with_html(page.as_str())
        .with_initialization_script(init)
        .with_devtools(false)
        // Do not grab keyboard focus when created; the user may be typing in the composer.
        .with_focused(false)
        .with_navigation_handler(|url| url.starts_with("about:") || url.starts_with("data:"))
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_ipc_handler(move |req| handle_ipc(&key, &token, req.body()))
        .build(&window)
        .ok()?;
    Some(Live {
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

/// Messages from the widget's host shell: its height, a follow-up question, or a script error.
fn handle_ipc(key: &str, token: &str, body: &str) {
    let Some((tok, json)) = body.split_once('\n') else { return };
    if tok != token {
        return;
    }
    let Ok(msg) = serde_json::from_str::<serde_json::Value>(json) else { return };
    match msg.get("t").and_then(|t| t.as_str()) {
        Some("h") => {
            let h = msg.get("v").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
            if h > 0.0 {
                let changed = {
                    let mut guard = HEIGHTS.lock().expect("heights");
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
}
