//! Native agent tools for controlling Gestu Desktop's built-in WebView2 browser pane.
//!
//! Architecture: `gestu-tools` does not depend on `gestu-app`. Instead, `gestu-app` installs an
//! [`Arc<dyn BrowserDriver>`] backed by `crate::browser_pane` at startup via
//! [`install_browser_driver`]. Tests can inject a mock driver per tool instance without touching
//! process-global state.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, OnceLock, RwLock};

use gestu_llm::stream::ToolSchema;
use serde_json::{Value, json};

use crate::gates::DestructiveActionType;
use crate::registry::{Tool, ToolContext, ToolEffect};

pub type BrowserFuture = Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>;

/// Coordinate-based pointer action dispatched directly inside WebView2 via Chromium DevTools
/// Protocol (`Input.dispatchMouseEvent`) without moving the user's Windows mouse cursor or
/// stealing OS focus.
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserPointerAction {
    pub x: f64,
    pub y: f64,
    /// Optional end coordinates for dragging sliders/cards/items or drag-selecting text.
    pub end_x: Option<f64>,
    pub end_y: Option<f64>,
    /// `"screenshot"` (maps pixel coords from the latest `browser_screenshot`) or `"viewport"` (CSS px).
    pub coord_space: String,
    /// `"left"` (default), `"right"`, or `"middle"`.
    pub button: String,
    /// Double-click when `true` (ignored when dragging).
    pub double: bool,
    /// Hover/move without pressing when `true`.
    pub hover_only: bool,
}

/// Optional high-resolution crop & zoom specification for `browser_screenshot`.
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserScreenshotRegion {
    /// Left X coordinate (or center X when `centered == true`).
    pub x: f64,
    /// Top Y coordinate (or center Y when `centered == true`).
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// When true (width/height omitted by caller), `(x, y)` is treated as the center of the crop box.
    pub centered: bool,
    /// `"screenshot"` (default, coordinates from the previous screenshot) or `"viewport"` (CSS px).
    pub coord_space: String,
    /// Hi-DPI rasterization / zoom scale factor (`1.0..=4.0`, default `2.5`).
    pub zoom: f64,
}

/// Draws a crisp, non-destructive coordinate grid overlay with numeric axis labels onto `img`
/// in source coordinate space (`origin_x..origin_x+span_w`, `origin_y..origin_y+span_h`) so
/// vision models can read exact pixel / CSS click coordinates directly off zoomed crops or full views.
pub fn draw_coordinate_grid(
    img: &mut image::RgbImage,
    origin_x: f64,
    origin_y: f64,
    span_w: f64,
    span_h: f64,
) {
    let w = img.width();
    let h = img.height();
    if w < 32 || h < 32 || span_w <= 1.0 || span_h <= 1.0 {
        return;
    }
    let pick_step = |span: f64| -> f64 {
        for candidate in [25.0, 50.0, 100.0, 200.0, 250.0, 500.0] {
            if span / candidate <= 8.5 {
                return candidate;
            }
        }
        500.0
    };
    let step_x = pick_step(span_w);
    let step_y = pick_step(span_h);

    let blend = |img: &mut image::RgbImage, px: u32, py: u32, r: u8, g: u8, b: u8, a: f32| {
        if px < img.width() && py < img.height() {
            let p = img.get_pixel_mut(px, py);
            p[0] = ((p[0] as f32) * (1.0 - a) + (r as f32) * a).round() as u8;
            p[1] = ((p[1] as f32) * (1.0 - a) + (g as f32) * a).round() as u8;
            p[2] = ((p[2] as f32) * (1.0 - a) + (b as f32) * a).round() as u8;
        }
    };

    // Tiny 3x5 bitmap font for digits 0..9 and '-'
    let glyph = |ch: char| -> [u8; 5] {
        match ch {
            '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
            '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
            '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
            '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
            '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
            '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
            '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
            '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
            '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
            '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
            '-' => [0b000, 0b000, 0b111, 0b000, 0b000],
            _ => [0; 5],
        }
    };

    let draw_label = |img: &mut image::RgbImage, lx: u32, ly: u32, text: &str| {
        let scale: u32 = 2;
        let char_w = 4 * scale;
        let box_w = (text.len() as u32) * char_w + 4;
        let box_h = 5 * scale + 4;
        for dy in 0..box_h {
            for dx in 0..box_w {
                blend(img, lx + dx, ly + dy, 10, 14, 24, 0.78);
            }
        }
        for (ci, ch) in text.chars().enumerate() {
            let rows = glyph(ch);
            let gx0 = lx + 2 + (ci as u32) * char_w;
            for (ry, bits) in rows.iter().enumerate() {
                for rx in 0..3u32 {
                    if (bits & (1 << (2 - rx))) != 0 {
                        for sy in 0..scale {
                            for sx in 0..scale {
                                blend(
                                    img,
                                    gx0 + rx * scale + sx,
                                    ly + 2 + (ry as u32) * scale + sy,
                                    110,
                                    245,
                                    255,
                                    0.96,
                                );
                            }
                        }
                    }
                }
            }
        }
    };

    // Vertical grid lines (X axis)
    let first_x = (origin_x / step_x).ceil() * step_x;
    let mut vx = first_x;
    while vx < origin_x + span_w - 2.0 {
        let px = (((vx - origin_x) / span_w) * (w as f64)).round() as u32;
        if px > 2 && px < w - 2 {
            for py in 0..h {
                blend(img, px, py, 0, 225, 255, 0.34);
            }
            let lbl = format!("{}", vx.round() as i64);
            draw_label(img, px.saturating_add(2).min(w.saturating_sub(42)), 2, &lbl);
        }
        vx += step_x;
    }

    // Horizontal grid lines (Y axis)
    let first_y = (origin_y / step_y).ceil() * step_y;
    let mut vy = first_y;
    while vy < origin_y + span_h - 2.0 {
        let py = (((vy - origin_y) / span_h) * (h as f64)).round() as u32;
        if py > 18 && py < h - 2 {
            for px in 0..w {
                blend(img, px, py, 0, 225, 255, 0.34);
            }
            let lbl = format!("{}", vy.round() as i64);
            draw_label(img, 2, py.saturating_add(2).min(h.saturating_sub(18)), &lbl);
        }
        vy += step_y;
    }
}

/// Crops and crisply zooms (`Lanczos3`) a rectangular region of any image file on disk (e.g. a
/// prior `browser_screenshot`, `desktop_screenshot`, or attached image), optionally overlaying a
/// pixel coordinate grid labeled in original image coordinates.
#[allow(clippy::too_many_arguments)]
pub fn zoom_image_file(
    src_path: &std::path::Path,
    out_dir: &std::path::Path,
    x: f64,
    y: f64,
    width: Option<f64>,
    height: Option<f64>,
    zoom: f64,
    grid_overlay: bool,
) -> Result<Value, String> {
    if !src_path.is_file() {
        return Err(format!("Image file not found: {}", src_path.display()));
    }
    let dyn_img = image::open(src_path)
        .map_err(|e| format!("Failed opening image '{}': {e}", src_path.display()))?;
    let src_w = dyn_img.width().max(1);
    let src_h = dyn_img.height().max(1);
    let centered = width.is_none() && height.is_none();
    let req_w = width.unwrap_or((src_w as f64 * 0.35).clamp(120.0, 400.0)).max(24.0);
    let req_h = height.unwrap_or((src_h as f64 * 0.35).clamp(90.0, 300.0)).max(24.0);
    let raw_x = if centered { x - req_w * 0.5 } else { x };
    let raw_y = if centered { y - req_h * 0.5 } else { y };
    let cx = raw_x.clamp(0.0, (src_w.saturating_sub(1)) as f64).round() as u32;
    let cy = raw_y.clamp(0.0, (src_h.saturating_sub(1)) as f64).round() as u32;
    let cw = (req_w.round() as u32).clamp(16, src_w.saturating_sub(cx).max(1));
    let ch = (req_h.round() as u32).clamp(16, src_h.saturating_sub(cy).max(1));

    let cropped = dyn_img.crop_imm(cx, cy, cw, ch);
    let scale = zoom.clamp(1.0, 4.0);
    let mut target_w = ((cw as f64) * scale).round() as u32;
    let mut target_h = ((ch as f64) * scale).round() as u32;
    if target_w > 1280 || target_h > 1280 {
        let ratio = (1280.0 / (target_w.max(target_h) as f64)).min(1.0);
        target_w = ((target_w as f64) * ratio).round().max(1.0) as u32;
        target_h = ((target_h as f64) * ratio).round().max(1.0) as u32;
    }
    let resized = if target_w != cw || target_h != ch {
        cropped.resize_exact(target_w, target_h, image::imageops::FilterType::Lanczos3)
    } else {
        cropped
    };
    let mut rgb = resized.to_rgb8();
    if grid_overlay {
        draw_coordinate_grid(&mut rgb, cx as f64, cy as f64, cw as f64, ch as f64);
    }
    std::fs::create_dir_all(out_dir)
        .map_err(|e| format!("Failed creating screenshot dir: {e}"))?;
    let out_path = out_dir.join(format!("zoom_{}.jpg", chrono::Utc::now().timestamp_millis()));
    let mut file = std::fs::File::create(&out_path)
        .map_err(|e| format!("Failed creating zoomed image: {e}"))?;
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut file, 90);
    enc.encode_image(&rgb)
        .map_err(|e| format!("Failed encoding zoomed JPEG: {e}"))?;

    Ok(json!({
        "success": true,
        "zoomed": true,
        "source_path": src_path.display().to_string(),
        "path": out_path.display().to_string(),
        "_inline_image_path": out_path.display().to_string(),
        "width": rgb.width(),
        "height": rgb.height(),
        "source_width": src_w,
        "source_height": src_h,
        "clip_x": cx,
        "clip_y": cy,
        "clip_width": cw,
        "clip_height": ch,
        "zoom_scale": scale,
        "grid_overlay": grid_overlay,
    }))
}

/// Host-supplied controller for Gestu Desktop's built-in persistent WebView2 browser.
pub trait BrowserDriver: Send + Sync {
    /// Ensure the built-in browser window exists (visible in Projects or popped beside Chat),
    /// navigate to `url` (or perform `"back"` / `"forward"` / `"reload"`), wait for page load,
    /// and return a compact snapshot payload (`url`, `title`, `text`, `elements`, `console_errors`).
    fn navigate(&self, url: &str, wait_ms: u64) -> BrowserFuture;

    /// Perform a history action (`"back"`, `"forward"`, `"reload"`), wait briefly for load/settle,
    /// and return a fresh snapshot payload.
    fn history_action(&self, action: &str, wait_ms: u64) -> BrowserFuture;

    /// Read the active page as a compact LLM-friendly view (URL, title, scroll state,
    /// viewport-first numbered interactive elements with ads/dupes filtered, readable main text,
    /// and JS errors). Optional `filter` searches the entire DOM for matching elements & lines.
    fn snapshot(
        &self,
        max_text_chars: usize,
        max_elements: usize,
        filter: Option<String>,
        include_selectors: bool,
    ) -> BrowserFuture;

    /// Click an interactive element by 1-based `index` (from the latest snapshot `[N]`), CSS
    /// `selector`, or visible `text`, wait for navigation/DOM settle, and return the refreshed view.
    fn click(
        &self,
        index: Option<usize>,
        selector: Option<String>,
        text: Option<String>,
    ) -> BrowserFuture;

    /// Dispatch a real in-browser pointer click, double-click, right-click, hover, or drag/select
    /// at `(x, y)` (and optional `(end_x, end_y)`) inside WebView2 via CDP without touching the
    /// user's OS mouse cursor or keyboard focus.
    fn click_at(&self, _action: BrowserPointerAction) -> BrowserFuture {
        Box::pin(async {
            Err("Coordinate browser input is not supported by this browser driver.".into())
        })
    }

    /// Focus an input / textarea / select / contenteditable element by `index`, visible `label`
    /// (placeholder / aria-label / `<label>` / name), or CSS `selector`, optionally clear & set
    /// `text` (triggering React/Vue/DOM `input` & `change` events), optionally send `press_key`,
    /// and optionally submit the enclosing form + wait for updated page view.
    #[allow(clippy::too_many_arguments)]
    fn type_text(
        &self,
        index: Option<usize>,
        selector: Option<String>,
        label: Option<String>,
        text: Option<String>,
        clear: bool,
        submit: bool,
        press_key: Option<String>,
    ) -> BrowserFuture;

    /// Scroll the page (`"down"`, `"up"`, `"top"`, `"bottom"`) by `amount` pixels, or scroll
    /// `selector` / `index` into view, then return a refreshed viewport-first compact snapshot.
    fn scroll(
        &self,
        direction: String,
        amount: i32,
        index: Option<usize>,
        selector: Option<String>,
    ) -> BrowserFuture;

    /// Evaluate a JavaScript expression or async function body inside the active page and return
    /// its JSON-serialized result.
    fn eval_js(&self, expression: String) -> BrowserFuture;

    /// Capture the built-in browser window to a JPEG file inside `out_dir` and return its metadata
    /// (including `path`, `_inline_image_path`, `width`, `height`, `url`, `title`).
    fn screenshot(&self, out_dir: PathBuf) -> BrowserFuture;

    /// Capture a full viewport or Hi-DPI zoomed rectangular crop (`region`) with an optional
    /// coordinate grid overlay (`grid_overlay`) via Chromium CDP `Page.captureScreenshot`.
    fn screenshot_with_options(
        &self,
        out_dir: PathBuf,
        region: Option<BrowserScreenshotRegion>,
        grid_overlay: bool,
    ) -> BrowserFuture {
        let _ = (region, grid_overlay);
        self.screenshot(out_dir)
    }

    /// List, open, switch, or close browser tabs (full multi-tab support in Chrome Debug Mode / CDP;
    /// single active tab summary in built-in WebView2).
    fn manage_tabs(
        &self,
        action: &str,
        _url: Option<String>,
        _tab_id: Option<String>,
        _index: Option<usize>,
    ) -> BrowserFuture {
        let act = action.to_string();
        Box::pin(async move {
            Ok(json!({
                "success": true,
                "action": act,
                "tabs": [],
                "note": "Multi-tab management requires Google Chrome Debug Mode (Settings -> Integrations -> Browser Automation or /chrome)."
            }))
        })
    }
}

static GLOBAL_BROWSER_DRIVER: OnceLock<RwLock<Option<Arc<dyn BrowserDriver>>>> = OnceLock::new();

fn driver_slot() -> &'static RwLock<Option<Arc<dyn BrowserDriver>>> {
    GLOBAL_BROWSER_DRIVER.get_or_init(|| RwLock::new(None))
}

/// Installs the live desktop WebView2 [`BrowserDriver`] (called once by `gestu-app` on startup).
pub fn install_browser_driver(driver: Arc<dyn BrowserDriver>) {
    if let Ok(mut guard) = driver_slot().write() {
        *guard = Some(driver);
    }
}

/// Returns the currently installed global [`BrowserDriver`], if running inside Gestu Desktop GUI.
pub fn global_browser_driver() -> Option<Arc<dyn BrowserDriver>> {
    driver_slot()
        .read()
        .ok()
        .and_then(|g| g.clone())
}

fn resolve_driver(override_driver: &Option<Arc<dyn BrowserDriver>>) -> Result<Arc<dyn BrowserDriver>, Value> {
    override_driver
        .clone()
        .or_else(global_browser_driver)
        .ok_or_else(|| {
            json!({
                "success": false,
                "error": "Built-in browser control is only available inside the Gestu Desktop GUI (no active WebView2 driver)."
            })
        })
}

async fn confirm_browser_action(
    ctx: &ToolContext,
    title: &str,
    summary: &str,
    details: Vec<(String, String)>,
    target: &str,
) -> Result<(), Value> {
    if !ctx.unattended
        && let Some(gates) = &ctx.gates
        && !gates
            .action
            .confirm_action(
                DestructiveActionType::Other,
                title,
                summary,
                details,
                target,
                ctx.conversation_id.clone(),
            )
            .await
    {
        return Err(json!({
            "success": false,
            "error": format!("User declined {title}.")
        }));
    }
    Ok(())
}

// --- 1. browser_navigate -----------------------------------------------------

pub struct BrowserNavigateTool {
    driver: Option<Arc<dyn BrowserDriver>>,
}

impl BrowserNavigateTool {
    pub fn new(driver: Option<Arc<dyn BrowserDriver>>) -> Self {
        Self { driver }
    }
}

impl Tool for BrowserNavigateTool {
    fn id(&self) -> &'static str {
        "browser_navigate"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Open or navigate Gestu's built-in persistent WebView2 browser to an http/https/localhost URL or search query (or run history action 'back', 'forward', 'reload'). Waits for full load and returns a compact page view with numbered [N] interactive elements ready for browser_click/browser_type.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "URL, localhost address, or search query (e.g. 'https://example.com' or 'http://localhost:3000')" },
                    "action": { "type": "string", "enum": ["back", "forward", "reload"], "description": "Optional history navigation instead of url" },
                    "wait_ms": { "type": "integer", "description": "Optional settle delay after page load in ms (0..10000, default 500)" }
                }
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let driver = match resolve_driver(&self.driver) {
                Ok(d) => d,
                Err(e) => return e,
            };
            let wait_ms = args
                .get("wait_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(500)
                .min(10_000);
            if let Some(action) = args
                .get("action")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
            {
                if !matches!(action.as_str(), "back" | "forward" | "reload") {
                    return json!({ "success": false, "error": format!("Unsupported browser action '{action}' (expected back, forward, or reload)") });
                }
                if let Err(e) = confirm_browser_action(
                    ctx,
                    "Built-in browser navigation",
                    &format!("Browser {action}"),
                    vec![("Action".into(), action.clone())],
                    &action,
                )
                .await
                {
                    return e;
                }
                return match driver.history_action(&action, wait_ms).await {
                    Ok(v) => v,
                    Err(e) => json!({ "success": false, "error": e }),
                };
            }

            let Some(url) = args
                .get("url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return json!({ "success": false, "error": "Either 'url' or 'action' (back/forward/reload) is required." });
            };

            if let Err(e) = confirm_browser_action(
                ctx,
                "Navigate built-in browser",
                url,
                vec![("URL".into(), url.to_string())],
                url,
            )
            .await
            {
                return e;
            }

            match driver.navigate(url, wait_ms).await {
                Ok(v) => v,
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

// --- 2. browser_snapshot -----------------------------------------------------

pub struct BrowserSnapshotTool {
    driver: Option<Arc<dyn BrowserDriver>>,
}

impl BrowserSnapshotTool {
    pub fn new(driver: Option<Arc<dyn BrowserDriver>>) -> Self {
        Self { driver }
    }
}

impl Tool for BrowserSnapshotTool {
    fn id(&self) -> &'static str {
        "browser_snapshot"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Inspect the current browser page as a compact view: URL, title, scroll %, viewport-first numbered [N] interactive elements (ads/dupes filtered), and readable text. Pass `filter` (keyword) on long pages to find matching links, buttons, inputs, and text lines anywhere on the page.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "filter": { "type": "string", "description": "Optional case-insensitive keyword filter to find matching elements & text anywhere on the page (e.g. 'Results', 'Sign in', 'FURIA')" },
                    "max_text_chars": { "type": "integer", "description": "Max readable text chars to return (400..12000, default 2200)" },
                    "max_elements": { "type": "integer", "description": "Max interactive elements to enumerate (10..120, default 35)" },
                    "include_selectors": { "type": "boolean", "description": "Include CSS selectors map for debugging (default false)" },
                    "wait_ms": { "type": "integer", "description": "Optional delay in milliseconds (0..10000, default 0) before snapshotting so animations or async updates settle" }
                }
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, _ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let driver = match resolve_driver(&self.driver) {
                Ok(d) => d,
                Err(e) => return e,
            };
            let wait_ms = args
                .get("wait_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                .min(10_000);
            if wait_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
            }
            let max_text = args
                .get("max_text_chars")
                .and_then(|v| v.as_u64())
                .map(|n| (n as usize).clamp(400, 12_000))
                .unwrap_or(2_200);
            let max_elems = args
                .get("max_elements")
                .and_then(|v| v.as_u64())
                .map(|n| (n as usize).clamp(10, 120))
                .unwrap_or(35);
            let filter = args
                .get("filter")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let include_selectors = args
                .get("include_selectors")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            match driver
                .snapshot(max_text, max_elems, filter, include_selectors)
                .await
            {
                Ok(v) => v,
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

// --- 3. browser_click --------------------------------------------------------

pub struct BrowserClickTool {
    driver: Option<Arc<dyn BrowserDriver>>,
}

impl BrowserClickTool {
    pub fn new(driver: Option<Arc<dyn BrowserDriver>>) -> Self {
        Self { driver }
    }
}

impl Tool for BrowserClickTool {
    fn id(&self) -> &'static str {
        "browser_click"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Click, double-click, right-click, hover, drag, or drag-select text inside Gestu's built-in browser WITHOUT taking over the user's mouse or keyboard. Target by DOM `index` ([N]), `text`, or `selector`, OR pass `x` and `y` coordinates from `browser_screenshot` (`coord_space='screenshot'` default, or `'viewport'` CSS px — works on canvas games, custom controls, sliders, and overlays). Pass `end_x`+`end_y` to drag or select text inside the page.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "index": { "type": "integer", "description": "1-based [N] element index from the latest page view (preferred for standard DOM controls)" },
                    "text": { "type": "string", "description": "Visible button/link label text to match (also used as fallback if index shifted)" },
                    "selector": { "type": "string", "description": "Optional CSS selector (e.g. 'button[type=submit]')" },
                    "x": { "type": "number", "description": "X coordinate inside the built-in browser (use with y for canvas, custom UI, or visual clicking without moving the OS cursor)" },
                    "y": { "type": "number", "description": "Y coordinate inside the built-in browser (use with x)" },
                    "end_x": { "type": "number", "description": "Optional destination X coordinate for in-browser drag or text drag-selection (use with end_y)" },
                    "end_y": { "type": "number", "description": "Optional destination Y coordinate for in-browser drag or text drag-selection (use with end_x)" },
                    "coord_space": { "type": "string", "enum": ["screenshot", "viewport"], "description": "Coordinate space for x/y/end_x/end_y: 'screenshot' (default, pixel coords on browser_screenshot) or 'viewport' (CSS pixels)" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"], "description": "Mouse button for coordinate clicks/drags (default 'left')" },
                    "double": { "type": "boolean", "description": "Double-click at (x, y) (default false)" },
                    "hover_only": { "type": "boolean", "description": "Move/hover pointer to (x, y) without clicking (default false)" },
                    "wait_ms": { "type": "integer", "description": "Optional extra delay in milliseconds (0..10000, default 0) after clicking/dragging before re-capturing the page view, useful for animations or transitions" }
                }
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let driver = match resolve_driver(&self.driver) {
                Ok(d) => d,
                Err(e) => return e,
            };
            let wait_ms = args
                .get("wait_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                .min(10_000);
            let x = args.get("x").and_then(|v| v.as_f64()).filter(|n| n.is_finite());
            let y = args.get("y").and_then(|v| v.as_f64()).filter(|n| n.is_finite());
            if let (Some(x), Some(y)) = (x, y) {
                let end_x = args.get("end_x").and_then(|v| v.as_f64()).filter(|n| n.is_finite());
                let end_y = args.get("end_y").and_then(|v| v.as_f64()).filter(|n| n.is_finite());
                let coord_space = args
                    .get("coord_space")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| matches!(s.as_str(), "screenshot" | "viewport"))
                    .unwrap_or_else(|| "screenshot".to_string());
                let button = args
                    .get("button")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| matches!(s.as_str(), "left" | "right" | "middle"))
                    .unwrap_or_else(|| "left".to_string());
                let double = args.get("double").and_then(|v| v.as_bool()).unwrap_or(false);
                let hover_only = args.get("hover_only").and_then(|v| v.as_bool()).unwrap_or(false);
                let action_desc = if let (Some(ex), Some(ey)) = (end_x, end_y) {
                    format!("Drag ({x:.0}, {y:.0}) -> ({ex:.0}, {ey:.0}) [{coord_space}]")
                } else if hover_only {
                    format!("Hover ({x:.0}, {y:.0}) [{coord_space}]")
                } else if double {
                    format!("Double-click ({x:.0}, {y:.0}) [{coord_space}]")
                } else {
                    format!("Click ({x:.0}, {y:.0}) [{coord_space}]")
                };
                if let Err(e) = confirm_browser_action(
                    ctx,
                    "Interact inside built-in browser",
                    &action_desc,
                    vec![("Action".into(), action_desc.clone())],
                    &action_desc,
                )
                .await
                {
                    return e;
                }
                let req = BrowserPointerAction {
                    x,
                    y,
                    end_x,
                    end_y,
                    coord_space,
                    button,
                    double,
                    hover_only,
                };
                return match driver.click_at(req).await {
                    Ok(mut v) => {
                        if wait_ms > 0 && v.get("success").and_then(|s| s.as_bool()).unwrap_or(false) {
                            tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
                            if let Ok(fresh) = driver.snapshot(2_200, 35, None, false).await {
                                merge_settled_snapshot(&mut v, &fresh);
                            }
                        }
                        v
                    }
                    Err(e) => json!({ "success": false, "error": e }),
                };
            }

            let index = args.get("index").and_then(|v| v.as_u64()).map(|n| n as usize);
            let selector = args
                .get("selector")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if index.is_none() && selector.is_none() && text.is_none() {
                return json!({ "success": false, "error": "Provide 'x' and 'y' coordinates, or at least one of 'index', 'selector', or 'text'." });
            }
            let target_desc = index
                .map(|i| format!("element #{i}"))
                .or_else(|| selector.clone())
                .or_else(|| text.clone())
                .unwrap_or_default();
            if let Err(e) = confirm_browser_action(
                ctx,
                "Click in built-in browser",
                &format!("Click {target_desc}"),
                vec![("Target".into(), target_desc.clone())],
                &target_desc,
            )
            .await
            {
                return e;
            }
            match driver.click(index, selector, text).await {
                Ok(mut v) => {
                    if wait_ms > 0 && v.get("success").and_then(|s| s.as_bool()).unwrap_or(false) {
                        tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
                        if let Ok(fresh) = driver.snapshot(2_200, 35, None, false).await {
                            merge_settled_snapshot(&mut v, &fresh);
                        }
                    }
                    v
                }
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

// --- 4. browser_type ---------------------------------------------------------

pub struct BrowserTypeTool {
    driver: Option<Arc<dyn BrowserDriver>>,
}

impl BrowserTypeTool {
    pub fn new(driver: Option<Arc<dyn BrowserDriver>>) -> Self {
        Self { driver }
    }
}

impl Tool for BrowserTypeTool {
    fn id(&self) -> &'static str {
        "browser_type"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Type text or send keyboard keys/shortcuts inside Gestu's built-in browser WITHOUT taking over the user's OS keyboard. Target a form field by `index` ([N]), `label`, or `selector`, OR omit them to send direct in-browser keyboard input into the focused page/canvas (e.g. `press_key='Space'`, `'Enter'`, `'ArrowRight'`, `'Ctrl+A'`, or game hotkeys).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "index": { "type": "integer", "description": "1-based [N] element index from the latest page view" },
                    "label": { "type": "string", "description": "Visible label, placeholder, aria-label, or field name (e.g. 'Search')" },
                    "selector": { "type": "string", "description": "Optional CSS selector for the input field" },
                    "text": { "type": "string", "description": "Text or select-option label/value to enter (optional if press_key is set)" },
                    "clear": { "type": "boolean", "description": "Clear existing value first (default true)" },
                    "submit": { "type": "boolean", "description": "Press Enter / submit enclosing form after typing and wait for new page view (default false)" },
                    "press_key": { "type": "string", "description": "Key or shortcut to dispatch inside the browser (e.g. 'Enter', 'Escape', 'Tab', 'Space', 'Backspace', 'ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Ctrl+A', 'Ctrl+C', or a single key like 'h')" },
                    "wait_ms": { "type": "integer", "description": "Optional extra delay in milliseconds (0..10000, default 0) after typing/submitting before refreshing the page view" }
                }
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let driver = match resolve_driver(&self.driver) {
                Ok(d) => d,
                Err(e) => return e,
            };
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let press_key = args
                .get("press_key")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if text.is_none() && press_key.is_none() {
                return json!({ "success": false, "error": "Provide 'text' to enter or 'press_key' (e.g. Enter, Space, Escape, ArrowRight, Ctrl+A)." });
            }
            let index = args.get("index").and_then(|v| v.as_u64()).map(|n| n as usize);
            let selector = args
                .get("selector")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let label = args
                .get("label")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let clear = args.get("clear").and_then(|v| v.as_bool()).unwrap_or(true);
            let submit = args.get("submit").and_then(|v| v.as_bool()).unwrap_or(false);
            let target_desc = index
                .map(|i| format!("element #{i}"))
                .or_else(|| label.clone())
                .or_else(|| selector.clone())
                .unwrap_or_else(|| "focused/primary search input".to_string());
            let preview: String = text
                .as_deref()
                .map(|t| t.chars().take(80).collect())
                .unwrap_or_else(|| format!("[key: {}]", press_key.as_deref().unwrap_or("")));
            if let Err(e) = confirm_browser_action(
                ctx,
                "Type in built-in browser",
                &format!("Type into {target_desc}"),
                vec![
                    ("Target".into(), target_desc.clone()),
                    ("Text".into(), preview),
                    ("Submit".into(), submit.to_string()),
                ],
                &target_desc,
            )
            .await
            {
                return e;
            }
            let wait_ms = args
                .get("wait_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                .min(10_000);
            match driver
                .type_text(index, selector, label, text, clear, submit, press_key)
                .await
            {
                Ok(mut v) => {
                    if wait_ms > 0 && v.get("success").and_then(|s| s.as_bool()).unwrap_or(false) {
                        tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
                        if let Ok(fresh) = driver.snapshot(2_200, 35, None, false).await {
                            merge_settled_snapshot(&mut v, &fresh);
                        }
                    }
                    v
                }
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

// --- 5. browser_scroll -------------------------------------------------------

pub struct BrowserScrollTool {
    driver: Option<Arc<dyn BrowserDriver>>,
}

impl BrowserScrollTool {
    pub fn new(driver: Option<Arc<dyn BrowserDriver>>) -> Self {
        Self { driver }
    }
}

impl Tool for BrowserScrollTool {
    fn id(&self) -> &'static str {
        "browser_scroll"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Scroll the built-in browser page ('down', 'up', 'top', 'bottom') or scroll an `index`/`selector` into view, then automatically return the refreshed viewport-first compact page view with updated [N] interactive elements.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "direction": { "type": "string", "enum": ["down", "up", "top", "bottom"], "description": "Scroll direction (default 'down')" },
                    "amount": { "type": "integer", "description": "Pixels to scroll for up/down (default 700)" },
                    "index": { "type": "integer", "description": "Optional 1-based [N] element index to scroll into view" },
                    "selector": { "type": "string", "description": "Optional CSS selector to scroll into view" },
                    "wait_ms": { "type": "integer", "description": "Optional delay in milliseconds (0..10000, default 0) after scrolling before refreshing the page view (for lazy-loaded content)" }
                }
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, _ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let driver = match resolve_driver(&self.driver) {
                Ok(d) => d,
                Err(e) => return e,
            };
            let direction = args
                .get("direction")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| matches!(s.as_str(), "down" | "up" | "top" | "bottom"))
                .unwrap_or_else(|| "down".to_string());
            let amount = args
                .get("amount")
                .and_then(|v| v.as_i64())
                .map(|n| n.clamp(50, 10_000) as i32)
                .unwrap_or(700);
            let index = args.get("index").and_then(|v| v.as_u64()).map(|n| n as usize);
            let selector = args
                .get("selector")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let wait_ms = args
                .get("wait_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                .min(10_000);
            match driver.scroll(direction, amount, index, selector).await {
                Ok(mut v) => {
                    if wait_ms > 0 && v.get("success").and_then(|s| s.as_bool()).unwrap_or(false) {
                        tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
                        if let Ok(fresh) = driver.snapshot(2_200, 35, None, false).await {
                            merge_settled_snapshot(&mut v, &fresh);
                        }
                    }
                    v
                }
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

// --- 6. browser_eval ---------------------------------------------------------

pub struct BrowserEvalTool {
    driver: Option<Arc<dyn BrowserDriver>>,
}

impl BrowserEvalTool {
    pub fn new(driver: Option<Arc<dyn BrowserDriver>>) -> Self {
        Self { driver }
    }
}

impl Tool for BrowserEvalTool {
    fn id(&self) -> &'static str {
        "browser_eval"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Run JavaScript inside the active page of Gestu's built-in WebView2 browser and return its JSON result (supports `return ...` or an expression, including `await`). Ideal for inspecting DOM state, computed CSS, or verifying web apps you built.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "expression": { "type": "string", "description": "JavaScript expression or function body returning a JSON-serializable value" }
                },
                "required": ["expression"]
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let driver = match resolve_driver(&self.driver) {
                Ok(d) => d,
                Err(e) => return e,
            };
            let Some(expr) = args
                .get("expression")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
            else {
                return json!({ "success": false, "error": "'expression' is required." });
            };
            let preview: String = expr.chars().take(120).collect();
            if let Err(e) = confirm_browser_action(
                ctx,
                "Run JavaScript in built-in browser",
                &preview,
                vec![("JavaScript".into(), expr.clone())],
                &preview,
            )
            .await
            {
                return e;
            }
            match driver.eval_js(expr).await {
                Ok(v) => v,
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

// --- 7. browser_screenshot ---------------------------------------------------

pub struct BrowserScreenshotTool {
    driver: Option<Arc<dyn BrowserDriver>>,
}

impl BrowserScreenshotTool {
    pub fn new(driver: Option<Arc<dyn BrowserDriver>>) -> Self {
        Self { driver }
    }
}

impl Tool for BrowserScreenshotTool {
    fn id(&self) -> &'static str {
        "browser_screenshot"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Capture a visual JPEG screenshot of the browser viewport (WebView2 or Google Chrome Debug Mode) and attach it inline with `width`/`height` and `viewport_width`/`viewport_height`. Supports native Hi-DPI region crop/zoom (`x`, `y`, optional `width`/`height`, `zoom: 1..4`, `grid_overlay: true`) — to minimize vision token cost on multi-step visual loops, take one overview shot first and then crop only the active region (`x`, `y`, `width`, `height`, `zoom: 1..2`) on follow-up captures, or pass `image_path` to zoom an existing image file.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "wait_ms": { "type": "integer", "description": "Optional delay in milliseconds (0..10000, default 0) before capturing to let animations or async UI settle" },
                    "x": { "type": "number", "description": "Optional X coordinate to zoom/crop around (top-left if width/height given, or center if omitted)" },
                    "y": { "type": "number", "description": "Optional Y coordinate to zoom/crop around (top-left if width/height given, or center if omitted)" },
                    "width": { "type": "number", "description": "Optional crop width in coord_space units (default 320 when x/y given without width)" },
                    "height": { "type": "number", "description": "Optional crop height in coord_space units (default 220 when x/y given without height)" },
                    "coord_space": { "type": "string", "enum": ["screenshot", "viewport"], "description": "Coordinate system for x/y/width/height: 'screenshot' (default, matches last browser_screenshot) or 'viewport' (CSS px)" },
                    "zoom": { "type": "number", "description": "Hi-DPI zoom scale factor 1.0..4.0 (default 2.5 when cropping a region)" },
                    "grid_overlay": { "type": "boolean", "description": "Overlay crisp coordinate grid lines + axis numbers (default true when zooming a region, false on full viewport)" },
                    "image_path": { "type": "string", "description": "Optional path to an existing screenshot or image file on disk to crop & zoom directly without re-capturing the live page" }
                }
            }),
        }
    }
    fn execute<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let out_dir = ctx.data_dir.join("screenshots");
            let x = args.get("x").and_then(|v| v.as_f64());
            let y = args.get("y").and_then(|v| v.as_f64());
            let width = args.get("width").and_then(|v| v.as_f64()).filter(|&v| v > 0.0);
            let height = args.get("height").and_then(|v| v.as_f64()).filter(|&v| v > 0.0);
            let zoom = args
                .get("zoom")
                .and_then(|v| v.as_f64())
                .unwrap_or(2.5)
                .clamp(1.0, 4.0);

            if let Some(img_path_str) = args
                .get("image_path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let src = PathBuf::from(img_path_str);
                let cx = x.unwrap_or(0.0);
                let cy = y.unwrap_or(0.0);
                let grid = args
                    .get("grid_overlay")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                return match zoom_image_file(&src, &out_dir, cx, cy, width, height, zoom, grid) {
                    Ok(v) => v,
                    Err(e) => json!({ "success": false, "error": e }),
                };
            }

            let driver = match resolve_driver(&self.driver) {
                Ok(d) => d,
                Err(e) => return e,
            };
            let wait_ms = args
                .get("wait_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                .min(10_000);
            if wait_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
            }
            let region = match (x, y) {
                (Some(rx), Some(ry)) => {
                    let centered = width.is_none() && height.is_none();
                    let coord_space = args
                        .get("coord_space")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| matches!(s.as_str(), "screenshot" | "viewport"))
                        .unwrap_or_else(|| "screenshot".to_string());
                    Some(BrowserScreenshotRegion {
                        x: rx,
                        y: ry,
                        width: width.unwrap_or(320.0),
                        height: height.unwrap_or(220.0),
                        centered,
                        coord_space,
                        zoom,
                    })
                }
                _ => None,
            };
            let grid_overlay = args
                .get("grid_overlay")
                .and_then(|v| v.as_bool())
                .unwrap_or(region.is_some());

            let res = if region.is_some() || grid_overlay {
                driver
                    .screenshot_with_options(out_dir, region, grid_overlay)
                    .await
            } else {
                driver.screenshot(out_dir).await
            };
            match res {
                Ok(v) => v,
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

pub fn browser_tools() -> Vec<Arc<dyn Tool>> {
    browser_tools_with_driver(None)
}

fn merge_settled_snapshot(target: &mut Value, fresh: &Value) {
    let (Some(dst), Some(src)) = (target.as_object_mut(), fresh.as_object()) else {
        return;
    };
    for key in ["url", "title", "element_count", "view"] {
        if let Some(val) = src.get(key) {
            dst.insert(key.to_string(), val.clone());
        }
    }
}

/// Tool: `browser_tabs` — list, open, switch, or close browser tabs (especially in Chrome Debug Mode / CDP).
pub struct BrowserTabsTool {
    driver: Option<Arc<dyn BrowserDriver>>,
}

impl BrowserTabsTool {
    pub fn new(driver: Option<Arc<dyn BrowserDriver>>) -> Self {
        Self { driver }
    }
}

impl Tool for BrowserTabsTool {
    fn id(&self) -> &'static str {
        "browser_tabs"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List, open, switch, or close browser tabs (full multi-tab support when connected to Google Chrome Debug Mode / CDP).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "new", "switch", "close"],
                        "description": "Tab operation: 'list' (default), 'new' (open a new tab), 'switch' (activate tab by index or tab_id), or 'close'."
                    },
                    "url": { "type": "string", "description": "Optional URL when action='new' (default 'about:blank')." },
                    "index": { "type": "integer", "description": "1-based tab index from action='list' for 'switch' or 'close'." },
                    "tab_id": { "type": "string", "description": "Optional Chrome target id for 'switch' or 'close'." }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        let driver_override = self.driver.clone();
        Box::pin(async move {
            let driver = match resolve_driver(&driver_override) {
                Ok(d) => d,
                Err(e) => return e,
            };
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| matches!(s.as_str(), "list" | "new" | "switch" | "close"))
                .unwrap_or_else(|| "list".to_string());
            let url = args
                .get("url")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let tab_id = args
                .get("tab_id")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let index = args
                .get("index")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);

            if action != "list"
                && let Err(denied) = confirm_browser_action(
                    ctx,
                    "Manage browser tab",
                    &format!("Browser tab action: {action}"),
                    vec![
                        ("Action".into(), action.clone()),
                        (
                            "Target".into(),
                            url.clone()
                                .or_else(|| tab_id.clone())
                                .or_else(|| index.map(|i| format!("tab #{i}")))
                                .unwrap_or_else(|| "active tab".into()),
                        ),
                    ],
                    &format!("browser_tabs:{action}"),
                )
                .await
            {
                return denied;
            }

            match driver.manage_tabs(&action, url, tab_id, index).await {
                Ok(v) => v,
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

pub fn browser_tools_with_driver(driver: Option<Arc<dyn BrowserDriver>>) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(BrowserNavigateTool::new(driver.clone())),
        Arc::new(BrowserSnapshotTool::new(driver.clone())),
        Arc::new(BrowserClickTool::new(driver.clone())),
        Arc::new(BrowserTypeTool::new(driver.clone())),
        Arc::new(BrowserScrollTool::new(driver.clone())),
        Arc::new(BrowserEvalTool::new(driver.clone())),
        Arc::new(BrowserScreenshotTool::new(driver.clone())),
        Arc::new(BrowserTabsTool::new(driver)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use gestu_storage::settings::AppSettings;
    use gestu_storage::{CommitmentStore, MemoryStore, TaskStore, TrustLedgerStore};
    use std::sync::Mutex;

    struct FakeBrowser {
        log: Mutex<Vec<String>>,
    }

    impl FakeBrowser {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                log: Mutex::new(Vec::new()),
            })
        }
    }

    impl BrowserDriver for FakeBrowser {
        fn navigate(&self, url: &str, _wait_ms: u64) -> BrowserFuture {
            self.log.lock().unwrap().push(format!("navigate:{url}"));
            let url = url.to_string();
            Box::pin(async move { Ok(json!({ "success": true, "url": url, "title": "Test Page" })) })
        }
        fn history_action(&self, action: &str, _wait_ms: u64) -> BrowserFuture {
            self.log.lock().unwrap().push(format!("history:{action}"));
            let action = action.to_string();
            Box::pin(async move { Ok(json!({ "success": true, "action": action })) })
        }
        fn snapshot(
            &self,
            max_text: usize,
            max_elems: usize,
            filter: Option<String>,
            include_selectors: bool,
        ) -> BrowserFuture {
            self.log.lock().unwrap().push(format!(
                "snapshot:{max_text}:{max_elems}:{filter:?}:{include_selectors}"
            ));
            Box::pin(async move {
                Ok(json!({
                    "success": true,
                    "url": "http://localhost:3000",
                    "title": "Demo",
                    "element_count": 1,
                    "view": "URL: http://localhost:3000\nTitle: Demo\n\nINTERACTIVE ELEMENTS:\n[1] button \"Submit\"",
                }))
            })
        }
        fn click(
            &self,
            index: Option<usize>,
            selector: Option<String>,
            text: Option<String>,
        ) -> BrowserFuture {
            self.log
                .lock()
                .unwrap()
                .push(format!("click:{index:?}:{selector:?}:{text:?}"));
            Box::pin(async move { Ok(json!({ "success": true, "clicked": true })) })
        }
        fn click_at(&self, action: BrowserPointerAction) -> BrowserFuture {
            self.log.lock().unwrap().push(format!(
                "click_at:{:.1},{:.1}->{:?},{:?}:{}:{}:d={}:h={}",
                action.x,
                action.y,
                action.end_x,
                action.end_y,
                action.coord_space,
                action.button,
                action.double,
                action.hover_only
            ));
            Box::pin(async move {
                Ok(json!({
                    "success": true,
                    "input_method": "cdp",
                    "selected_text": if action.end_x.is_some() { "Highlighted text" } else { "" },
                }))
            })
        }
        fn type_text(
            &self,
            index: Option<usize>,
            selector: Option<String>,
            label: Option<String>,
            text: Option<String>,
            clear: bool,
            submit: bool,
            press_key: Option<String>,
        ) -> BrowserFuture {
            self.log.lock().unwrap().push(format!(
                "type:{index:?}:{selector:?}:{label:?}:{text:?}:{clear}:{submit}:{press_key:?}"
            ));
            Box::pin(async move { Ok(json!({ "success": true, "typed": text })) })
        }
        fn scroll(
            &self,
            direction: String,
            amount: i32,
            index: Option<usize>,
            selector: Option<String>,
        ) -> BrowserFuture {
            self.log
                .lock()
                .unwrap()
                .push(format!("scroll:{direction}:{amount}:{index:?}:{selector:?}"));
            Box::pin(async move { Ok(json!({ "success": true, "direction": direction })) })
        }
        fn eval_js(&self, expression: String) -> BrowserFuture {
            self.log.lock().unwrap().push(format!("eval:{expression}"));
            Box::pin(async move { Ok(json!({ "success": true, "result": 42 })) })
        }
        fn screenshot(&self, out_dir: PathBuf) -> BrowserFuture {
            let p = out_dir.join("browser_test.jpg");
            self.log.lock().unwrap().push(format!("screenshot:{}", p.display()));
            Box::pin(async move {
                Ok(json!({
                    "success": true,
                    "path": p.display().to_string(),
                    "_inline_image_path": p.display().to_string()
                }))
            })
        }
    }

    fn make_ctx() -> ToolContext {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ws = std::env::temp_dir();
        ToolContext {
            settings: settings.clone(),
            data_dir: ws.clone(),
            workspace_dir: ws,
            conversation_id: Some("conv-browser".into()),
            unattended: false,
            pinned_notes: Arc::new(Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(MemoryStore::new(settings.clone())),
            task_store: Arc::new(TaskStore::new(settings.clone())),
            commitment_store: Arc::new(CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(TrustLedgerStore::new(settings)),
            gates: None,
            attach_child_pid: None,
        }
    }

    #[tokio::test]
    async fn browser_tools_dispatch_and_validate() {
        let fake = FakeBrowser::new();
        let ctx = make_ctx();
        let nav = BrowserNavigateTool::new(Some(fake.clone()));
        let out = nav
            .execute(json!({ "url": "http://localhost:3000" }), &ctx)
            .await;
        assert_eq!(out["success"], true);
        assert_eq!(out["url"], "http://localhost:3000");

        let back = nav.execute(json!({ "action": "back" }), &ctx).await;
        assert_eq!(back["success"], true);

        let snap = BrowserSnapshotTool::new(Some(fake.clone()))
            .execute(json!({ "filter": "Submit" }), &ctx)
            .await;
        assert!(
            snap["view"]
                .as_str()
                .is_some_and(|v| v.contains("[1] button \"Submit\""))
        );

        let click = BrowserClickTool::new(Some(fake.clone()))
            .execute(json!({ "index": 1 }), &ctx)
            .await;
        assert_eq!(click["success"], true);

        let bad_click = BrowserClickTool::new(Some(fake.clone()))
            .execute(json!({}), &ctx)
            .await;
        assert_eq!(bad_click["success"], false);

        let typed = BrowserTypeTool::new(Some(fake.clone()))
            .execute(
                json!({ "label": "Search", "text": "hello", "submit": true }),
                &ctx,
            )
            .await;
        assert_eq!(typed["success"], true);

        let key_only = BrowserTypeTool::new(Some(fake.clone()))
            .execute(json!({ "press_key": "Escape" }), &ctx)
            .await;
        assert_eq!(key_only["success"], true);

        let bad_type = BrowserTypeTool::new(Some(fake.clone()))
            .execute(json!({}), &ctx)
            .await;
        assert_eq!(bad_type["success"], false);

        let eval = BrowserEvalTool::new(Some(fake.clone()))
            .execute(json!({ "expression": "21 * 2" }), &ctx)
            .await;
        assert_eq!(eval["result"], 42);

        let shot = BrowserScreenshotTool::new(Some(fake.clone()))
            .execute(json!({}), &ctx)
            .await;
        assert!(shot["_inline_image_path"].as_str().unwrap().contains("browser_test.jpg"));

        let calls = fake.log.lock().unwrap();
        assert_eq!(calls.len(), 8);
        assert!(calls.iter().any(|c| c.contains("snapshot:2200:35:Some(\"Submit\"):false")));
        assert!(calls.iter().any(|c| c.contains("type:None:None:Some(\"Search\"):Some(\"hello\"):true:true:None")));
        assert!(calls.iter().any(|c| c.contains("type:None:None:None:None:true:false:Some(\"Escape\")")));
    }

    #[tokio::test]
    async fn browser_wait_ms_delays_and_refreshes_settled_view() {
        let fake = FakeBrowser::new();
        let ctx = make_ctx();

        let t0 = std::time::Instant::now();
        let shot = BrowserScreenshotTool::new(Some(fake.clone()))
            .execute(json!({ "wait_ms": 40 }), &ctx)
            .await;
        assert!(t0.elapsed() >= std::time::Duration::from_millis(30));
        assert_eq!(shot["success"], true);

        let t1 = std::time::Instant::now();
        let click = BrowserClickTool::new(Some(fake.clone()))
            .execute(json!({ "index": 1, "wait_ms": 40 }), &ctx)
            .await;
        assert!(t1.elapsed() >= std::time::Duration::from_millis(30));
        assert_eq!(click["success"], true);
        assert!(
            click["view"]
                .as_str()
                .is_some_and(|v| v.contains("[1] button \"Submit\"")),
            "post-wait click should include refreshed settled snapshot"
        );
    }

    #[tokio::test]
    async fn browser_click_supports_in_browser_coords_drag_and_cdp_keys() {
        let fake = FakeBrowser::new();
        let ctx = make_ctx();

        let pt_click = BrowserClickTool::new(Some(fake.clone()))
            .execute(json!({ "x": 420, "y": 510 }), &ctx)
            .await;
        assert_eq!(pt_click["success"], true);
        assert_eq!(pt_click["input_method"], "cdp");

        let drag_sel = BrowserClickTool::new(Some(fake.clone()))
            .execute(
                json!({ "x": 100, "y": 200, "end_x": 350, "end_y": 200, "coord_space": "viewport" }),
                &ctx,
            )
            .await;
        assert_eq!(drag_sel["success"], true);
        assert_eq!(drag_sel["selected_text"], "Highlighted text");

        let shortcut = BrowserTypeTool::new(Some(fake.clone()))
            .execute(json!({ "press_key": "Ctrl+A" }), &ctx)
            .await;
        assert_eq!(shortcut["success"], true);

        let log = fake.log.lock().unwrap();
        assert!(log.iter().any(|e| e == "click_at:420.0,510.0->None,None:screenshot:left:d=false:h=false"));
        assert!(log.iter().any(|e| e == "click_at:100.0,200.0->Some(350.0),Some(200.0):viewport:left:d=false:h=false"));
        assert!(log.iter().any(|e| e.contains("Some(\"Ctrl+A\")")));
    }

    #[tokio::test]
    async fn zoom_image_file_crops_upscales_and_draws_coordinate_grid() {
        let dir = std::env::temp_dir().join(format!("gestu-zoom-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let src_path = dir.join("sample.jpg");
        let base = image::RgbImage::from_pixel(640, 480, image::Rgb([30, 50, 70]));
        base.save(&src_path).unwrap();

        let out = zoom_image_file(&src_path, &dir, 100.0, 80.0, Some(200.0), Some(150.0), 2.5, true)
            .expect("zoom_image_file");
        assert_eq!(out["success"], true);
        assert_eq!(out["zoomed"], true);
        assert_eq!(out["clip_x"], 100);
        assert_eq!(out["clip_y"], 80);
        assert_eq!(out["clip_width"], 200);
        assert_eq!(out["clip_height"], 150);
        assert_eq!(out["width"], 500);
        assert_eq!(out["height"], 375);
        assert_eq!(out["grid_overlay"], true);
        let out_file = PathBuf::from(out["_inline_image_path"].as_str().unwrap());
        assert!(out_file.is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
