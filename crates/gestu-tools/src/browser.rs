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

/// Optional profile & tab targeting attached to any browser tool call.
///
/// Subagents automatically populate `profile` from `ToolContext::browser_profile`
/// so each subagent gets its own isolated WebView2 cookies, storage, and tabs
/// without interfering with the user's active browser tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrowserTarget {
    pub profile: Option<String>,
    pub tab_id: Option<String>,
}

impl BrowserTarget {
    pub fn is_empty(&self) -> bool {
        self.profile.is_none() && self.tab_id.is_none()
    }
}

/// Normalizes a browser profile identifier into a safe filesystem-friendly slug
/// (`[a-z0-9_-]`, max 48 chars). Returns `None` if empty or invalid.
pub fn sanitize_browser_profile_id(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len().min(48));
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '_' || lower == '-' {
            out.push(lower);
            prev_dash = lower == '-';
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '_').to_string();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        None
    } else {
        Some(trimmed)
    }
}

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
    let dyn_img = if let Some(id) = src_path.to_str().filter(|p| p.starts_with("gestu-frame:")) {
        let data = gestu_llm::control::TURN
            .try_with(|s| s.saved_image(id))
            .ok()
            .flatten()
            .ok_or("Frame expired or outside this turn")?;
        image::load_from_memory(&data)
    } else {
        if !src_path.is_file() {
            return Err(format!("Image file not found: {}", src_path.display()));
        }
        image::open(src_path)
    }
    .map_err(|e| format!("Failed opening image '{}': {e}", src_path.display()))?;
    let src_w = dyn_img.width().max(1);
    let src_h = dyn_img.height().max(1);
    let centered = width.is_none() && height.is_none();
    let req_w = width
        .unwrap_or((src_w as f64 * 0.35).clamp(120.0, 400.0))
        .max(24.0);
    let req_h = height
        .unwrap_or((src_h as f64 * 0.35).clamp(90.0, 300.0))
        .max(24.0);
    let raw_x = if centered { x - req_w * 0.5 } else { x };
    let raw_y = if centered { y - req_h * 0.5 } else { y };
    let cx = raw_x.clamp(0.0, (src_w.saturating_sub(1)) as f64).round() as u32;
    let cy = raw_y.clamp(0.0, (src_h.saturating_sub(1)) as f64).round() as u32;
    let cw = (req_w.round() as u32)
        .max(16)
        .min(src_w.saturating_sub(cx).max(1));
    let ch = (req_h.round() as u32)
        .max(16)
        .min(src_h.saturating_sub(cy).max(1));

    const ZOOM_MAX_DIM: u32 = 1920;
    let cropped = dyn_img.crop_imm(cx, cy, cw, ch);
    let scale = zoom.clamp(1.0, 4.0);
    let mut target_w = ((cw as f64) * scale).round() as u32;
    let mut target_h = ((ch as f64) * scale).round() as u32;
    if target_w > ZOOM_MAX_DIM || target_h > ZOOM_MAX_DIM {
        let ratio = (ZOOM_MAX_DIM as f64 / (target_w.max(target_h) as f64)).min(1.0);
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
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90)
        .encode_image(&rgb)
        .map_err(|e| e.to_string())?;
    let out_path = crate::control::put_image(out_dir, "zoom", bytes)?;
    Ok(json!({
        "success": true,
        "zoomed": true,
        "source_path": src_path.display().to_string(),
        "path": out_path,
        "_inline_image_path": out_path,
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
    /// Pin the document across any interactive approval delay.
    fn prepare_input(&self) -> BrowserFuture {
        Box::pin(async { Ok(json!({})) })
    }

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

    /// Hover is never implemented by falling back to a click.
    fn hover(
        &self,
        _index: Option<usize>,
        _selector: Option<String>,
        _text: Option<String>,
    ) -> BrowserFuture {
        Box::pin(async {
            Err("Element hover is unavailable in this driver. No input sent.".into())
        })
    }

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

    /// List, open, switch, or close browser tabs (full multi-tab support in both built-in WebView2
    /// and Chrome Debug Mode / CDP).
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
                "note": "Multi-tab management is unavailable on this browser driver."
            }))
        })
    }

    /// Return a driver handle scoped to a specific isolated browser profile and/or tab ID.
    fn scoped(&self, _target: BrowserTarget) -> Option<Arc<dyn BrowserDriver>> {
        None
    }

    /// List, create, switch, or delete isolated built-in browser user profiles.
    fn manage_profiles(
        &self,
        action: &str,
        _profile: Option<String>,
        _label: Option<String>,
    ) -> BrowserFuture {
        let act = action.to_string();
        Box::pin(async move {
            Ok(json!({
                "success": false,
                "action": act,
                "error": "Browser profiles are only supported by Gestu's built-in WebView2 browser."
            }))
        })
    }

    /// Close all tabs belonging to `profile` and optionally delete its on-disk user-data directory
    /// (used when cleaning up ephemeral subagent browser profiles).
    fn cleanup_profile(&self, _profile: &str, _delete_data: bool) -> BrowserFuture {
        Box::pin(async move { Ok(json!({ "success": true })) })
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
    driver_slot().read().ok().and_then(|g| g.clone())
}

fn resolve_driver(
    override_driver: &Option<Arc<dyn BrowserDriver>>,
) -> Result<Arc<dyn BrowserDriver>, Value> {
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

fn resolve_driver_for(
    override_driver: &Option<Arc<dyn BrowserDriver>>,
    args: &Value,
    ctx: &ToolContext,
) -> Result<Arc<dyn BrowserDriver>, Value> {
    let base = resolve_driver(override_driver)?;
    let arg_profile_raw = args
        .get("profile")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let arg_profile = match arg_profile_raw {
        Some(raw) => Some(sanitize_browser_profile_id(raw).ok_or_else(|| {
            json!({
                "success": false,
                "error": format!("Invalid browser profile id '{raw}'. Use letters, digits, '-' or '_'.")
            })
        })?),
        None => None,
    };

    // Subagents pinned to an isolated browser profile must stay inside that profile and
    // cannot escape into the user's `default` profile or another subagent's cookies.
    let profile = if ctx.subagent_mode.is_some()
        && let Some(pinned) = ctx.browser_profile.as_deref()
    {
        if let Some(ref requested) = arg_profile
            && !requested.eq_ignore_ascii_case(pinned)
        {
            return Err(json!({
                "success": false,
                "policy_denied": true,
                "error": format!(
                    "Subagent is pinned to isolated browser profile '{pinned}' and cannot access profile '{requested}'."
                )
            }));
        }
        Some(pinned.to_string())
    } else {
        arg_profile.or_else(|| ctx.browser_profile.clone())
    };

    let tab_id = args
        .get("tab_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let target = BrowserTarget { profile, tab_id };
    if target.is_empty() {
        Ok(base)
    } else {
        Ok(base.scoped(target).unwrap_or(base))
    }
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
    crate::control::check().map_err(|e| json!({"success":false,"error":e}))
}

async fn observe_action(
    driver: &dyn BrowserDriver,
    ctx: &ToolContext,
    args: &Value,
    mut out: Value,
    wait_ms: u64,
) -> Value {
    if out["success"] != true {
        return out;
    }
    crate::control::reset_pixels();
    out["delivery"] = json!("dispatched");
    if out["verification"].is_null() {
        out["verification"] = json!("unknown");
    }
    if wait_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
        if crate::control::check().is_ok()
            && let Ok(fresh) = driver.snapshot(2200, 35, None, false).await
        {
            merge_settled_snapshot(&mut out, &fresh);
        }
    }
    if let Some(expected) = args["expect_text"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
    {
        let until = tokio::time::Instant::now()
            + std::time::Duration::from_millis(
                args["timeout_ms"].as_u64().unwrap_or(1500).min(10000),
            );
        loop {
            if ["text", "title", "url", "body_text", "view"]
                .iter()
                .any(|k| out[*k].as_str().is_some_and(|s| s.contains(expected)))
            {
                out["verification"] = json!("expected_text_found");
                break;
            }
            if tokio::time::Instant::now() >= until || crate::control::check().is_err() {
                out["verification"] = json!("condition_unconfirmed");
                out["success"] = json!(false);
                out["error"] =
                    json!("Input dispatched. Expected text unconfirmed. Inspect before repeating.");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(65)).await;
            if let Ok(Ok(fresh)) =
                tokio::time::timeout_at(until, driver.snapshot(5000, 35, None, false)).await
            {
                merge_settled_snapshot(&mut out, &fresh);
            }
        }
    }
    if args["observe"] == true
        && crate::control::check().is_ok()
        && ctx.settings.is_tool_enabled("browser_screenshot", true)
    {
        match driver.screenshot(ctx.data_dir.join("screenshots")).await {
            Ok(view) => {
                if let Some(obj) = view.as_object() {
                    for (k, v) in obj {
                        if k != "success" {
                            out[k] = v.clone();
                        }
                    }
                }
            }
            Err(e) => out["observation_error"] = json!(e),
        }
    }
    out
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
            description: "Navigate the built-in browser to a URL/search query or run history action (back/forward/reload); returns numbered [N] elements.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "URL, localhost address, or search query" },
                    "action": { "type": "string", "enum": ["back", "forward", "reload"], "description": "History action instead of url" },
                    "wait_ms": { "type": "integer", "description": "Post-load delay in ms (0..10000, default 0)" },
                    "tab_id": { "type": "string", "description": "Target tab id (default: active)" },
                    "profile": { "type": "string", "description": "Browser profile id" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let driver = match resolve_driver_for(&self.driver, &args, ctx) {
                Ok(d) => d,
                Err(e) => return e,
            };
            let wait_ms = args
                .get("wait_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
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
            description: "Inspect the browser page: URL, title, scroll %, numbered [N] elements, and readable text. Pass `filter` on long pages to find matching items.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "filter": { "type": "string", "description": "Case-insensitive keyword filter" },
                    "max_text_chars": { "type": "integer", "description": "Max text chars (400..12000, default 2200)" },
                    "max_elements": { "type": "integer", "description": "Max elements (10..120, default 35)" },
                    "include_selectors": { "type": "boolean", "description": "Include CSS selectors (default false)" },
                    "wait_ms": { "type": "integer", "description": "Pre-snapshot delay in ms (0..10000, default 0)" },
                    "tab_id": { "type": "string", "description": "Target tab id" },
                    "profile": { "type": "string", "description": "Browser profile id" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let driver = match resolve_driver_for(&self.driver, &args, ctx) {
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

tokio::task_local! { static DIRECT_LABEL: bool; }
/// Available only for the duration of the current label click, including driver polling.
pub fn direct_label_click() -> bool {
    DIRECT_LABEL.try_with(|active| *active).unwrap_or(false)
}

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
            description: "Click, hover, or drag inside the built-in browser (never moves OS mouse). Target by `index` [N], `text`, `selector`, or `(x, y)` (plus `end_x`/`end_y` to drag).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id":{"type":"string","description":"Latest image ID for this tab"},
                    "observe":{"type":"boolean","description":"Return the next browser image with this result"},
                    "intent_id":{"type":"string","description":"Reuse for retries of the same action"},
                    "track":{"type":"boolean","description":"For a moving pixel target click its center from one screenshot. Reacquire locally just before input."},
                    "report_expected":{"type":"boolean","description":"With finish and expect_text, return the exact verified text as final answer."},
                    "finish":{"type":"boolean","description":"End immediately on final click. Return Done or the verified expected text."},
                    "expect_text":{"type":"string","description":"Wait locally for this page text after input"},
                    "timeout_ms":{"type":"integer","maximum":10000},
                    "index": { "type": "integer", "description": "1-based [N] element index" },
                    "text": { "type": "string", "description": "Visible label text to match" },
                    "selector": { "type": "string", "description": "CSS selector" },
                    "x": { "type": "number", "description": "X coordinate (with y, for canvas/custom UI)" },
                    "y": { "type": "number", "description": "Y coordinate (with x)" },
                    "end_x": { "type": "number", "description": "Drag destination X (with end_y)" },
                    "end_y": { "type": "number", "description": "Drag destination Y (with end_x)" },
                    "coord_space": { "type": "string", "enum": ["screenshot", "viewport"], "description": "Coord space: 'screenshot' (default) or 'viewport' CSS px" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"], "description": "Mouse button (default 'left')" },
                    "double": { "type": "boolean", "description": "Double-click (default false)" },
                    "hover_only": { "type": "boolean", "description": "Hover without clicking (default false)" },
                    "wait_ms": { "type": "integer", "description": "Post-action delay in ms (0..10000, default 0)" },
                    "tab_id": { "type": "string", "description": "Target tab id" },
                    "profile": { "type": "string", "description": "Browser profile id" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let driver = match resolve_driver_for(&self.driver, &args, ctx) {
                Ok(d) => d,
                Err(e) => return e,
            };
            if ctx.gates.is_some()
                && !ctx.unattended
                && let Err(e) = driver.prepare_input().await
            {
                return json!({"success":false,"error":e});
            }
            let wait_ms = args
                .get("wait_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                .min(10_000);
            let x = args
                .get("x")
                .and_then(|v| v.as_f64())
                .filter(|n| n.is_finite());
            let y = args
                .get("y")
                .and_then(|v| v.as_f64())
                .filter(|n| n.is_finite());
            if args["track"] == true && !ctx.settings.is_tool_enabled("browser_screenshot", true) {
                return json!({"success":false,"error":"Tracking needs browser screenshots"});
            }
            let ends = args.get("end_x").is_some() || args.get("end_y").is_some();
            let hover = args["hover_only"] == true;
            if ["hover_only", "double"]
                .iter()
                .any(|k| args.get(*k).is_some_and(|v| !v.is_boolean()))
                || (hover && (ends || args["double"] == true || args["finish"] == true))
                || (x.is_none()
                    && (args["double"] == true || args.get("button").is_some_and(|b| b != "left")))
            {
                return json!({"success":false,"error":"Invalid pointer options. Use a boolean hover_only alone for hovering. Use coordinates for double or non-left clicks."});
            }
            if ((args.get("x").is_some() || args.get("y").is_some() || ends)
                && (x.is_none() || y.is_none()))
                || (ends && (args["end_x"].as_f64().is_none() || args["end_y"].as_f64().is_none()))
                || args["coord_space"]
                    .as_str()
                    .is_some_and(|s| !matches!(s, "viewport" | "screenshot"))
                || args["button"]
                    .as_str()
                    .is_some_and(|s| !matches!(s, "left" | "middle" | "right"))
            {
                return json!({"success":false,"error":"Invalid pointer input. Use complete x/y and end_x/end_y pairs."});
            }
            if let (Some(x), Some(y)) = (x, y) {
                let end_x = args
                    .get("end_x")
                    .and_then(|v| v.as_f64())
                    .filter(|n| n.is_finite());
                let end_y = args
                    .get("end_y")
                    .and_then(|v| v.as_f64())
                    .filter(|n| n.is_finite());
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
                let double = args
                    .get("double")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let hover_only = args
                    .get("hover_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let action_desc = if let (Some(ex), Some(ey)) = (end_x, end_y) {
                    format!("Drag ({x:.0}, {y:.0}) -> ({ex:.0}, {ey:.0}) [{coord_space}]")
                } else if hover_only {
                    format!("Hover ({x:.0}, {y:.0}) [{coord_space}]")
                } else if double {
                    format!("Double-click ({x:.0}, {y:.0}) [{coord_space}]")
                } else {
                    format!(
                        "{} ({x:.0}, {y:.0}) [{coord_space}]",
                        if args["track"] == true {
                            "Track and click near"
                        } else {
                            "Click"
                        }
                    )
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
                return match crate::activity::during_input(driver.click_at(req)).await {
                    Ok(v) => observe_action(driver.as_ref(), ctx, &args, v, wait_ms).await,
                    Err(e) => json!({ "success": false, "error": e }),
                };
            }

            let index = args
                .get("index")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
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
                if hover {
                    "Hover in built-in browser"
                } else {
                    "Click in built-in browser"
                },
                &format!(
                    "{} {target_desc}",
                    if hover { "Hover over" } else { "Click" }
                ),
                vec![("Target".into(), target_desc.clone())],
                &target_desc,
            )
            .await
            {
                return e;
            }
            let direct = args["unique_text"] == true
                && text.is_some()
                && !hover
                && index.is_none()
                && selector.is_none()
                && args["finish"] == true
                && args.get("expect_text").is_none()
                && args["observe"] != true;
            let action = if hover {
                driver.hover(index, selector, text)
            } else {
                driver.click(index, selector, text)
            };
            match crate::activity::during_input(DIRECT_LABEL.scope(direct, action)).await {
                Ok(v) => observe_action(driver.as_ref(), ctx, &args, v, wait_ms).await,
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
            description: "Type text or send keys inside the built-in browser (never steals OS keyboard). Target by `index` [N], `label`, or `selector`, or omit to send to the focused element/canvas.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id":{"type":"string","description":"Latest image ID for this tab"},
                    "observe":{"type":"boolean","description":"Return the next browser image with this result"},
                    "intent_id":{"type":"string","description":"Reuse for retries of the same action"},
                    "expect_text":{"type":"string","description":"Wait locally for this page text after input"},
                    "timeout_ms":{"type":"integer","maximum":10000},
                    "index": { "type": "integer", "description": "1-based [N] element index" },
                    "label": { "type": "string", "description": "Field label, placeholder, or aria-label" },
                    "selector": { "type": "string", "description": "CSS selector" },
                    "text": { "type": "string", "description": "Text or select option to enter" },
                    "clear": { "type": "boolean", "description": "Clear existing value first (default true)" },
                    "submit": { "type": "boolean", "description": "Submit/Enter after typing (default false)" },
                    "press_key": { "type": "string", "description": "Key or chord (e.g. 'Enter', 'Escape', 'Space', 'ArrowRight', 'Ctrl+A')" },
                    "wait_ms": { "type": "integer", "description": "Post-action delay in ms (0..10000, default 0)" },
                    "tab_id": { "type": "string", "description": "Target tab id" },
                    "profile": { "type": "string", "description": "Browser profile id" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let driver = match resolve_driver_for(&self.driver, &args, ctx) {
                Ok(d) => d,
                Err(e) => return e,
            };
            if ctx.gates.is_some()
                && !ctx.unattended
                && let Err(e) = driver.prepare_input().await
            {
                return json!({"success":false,"error":e});
            }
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
            let index = args
                .get("index")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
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
            let submit = args
                .get("submit")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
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
            match crate::activity::during_input(
                driver.type_text(index, selector, label, text, clear, submit, press_key),
            )
            .await
            {
                Ok(v) => observe_action(driver.as_ref(), ctx, &args, v, wait_ms).await,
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
            description: "Scroll the browser page (down/up/top/bottom) or scroll an `index`/`selector` into view, returning refreshed [N] elements.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id":{"type":"string","description":"Latest image ID for this tab"},
                    "observe":{"type":"boolean","description":"Return the next browser image with this result"},
                    "intent_id":{"type":"string","description":"Reuse for retries of the same action"},
                    "expect_text":{"type":"string","description":"Wait locally for this page text after input"},
                    "timeout_ms":{"type":"integer","maximum":10000},
                    "direction": { "type": "string", "enum": ["down", "up", "top", "bottom"], "description": "Direction (default 'down')" },
                    "amount": { "type": "integer", "description": "Pixels for up/down (default 700)" },
                    "index": { "type": "integer", "description": "Element [N] to scroll into view" },
                    "selector": { "type": "string", "description": "CSS selector to scroll into view" },
                    "wait_ms": { "type": "integer", "description": "Post-scroll delay in ms (0..10000, default 0)" },
                    "tab_id": { "type": "string", "description": "Target tab id" },
                    "profile": { "type": "string", "description": "Browser profile id" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let driver = match resolve_driver_for(&self.driver, &args, ctx) {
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
            let index = args
                .get("index")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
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
            match crate::activity::during_input(driver.scroll(direction, amount, index, selector))
                .await
            {
                Ok(v) => observe_action(driver.as_ref(), ctx, &args, v, wait_ms).await,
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
            description: "Run JavaScript in the browser page (supports `return` and `await`) and return its JSON result.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "expression": { "type": "string", "description": "JS expression or body returning JSON" },
                    "tab_id": { "type": "string", "description": "Target tab id" },
                    "profile": { "type": "string", "description": "Browser profile id" }
                },
                "required": ["expression"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let driver = match resolve_driver_for(&self.driver, &args, ctx) {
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
            description: "Render the built-in WebView browser page viewport (DOM & web content) to JPEG for visual inspection, with optional sub-region magnification or saved tab-frame inspection.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "frame_id":{"type":"string","description":"Latest image ID for this tab"},
                    "wait_for_change_ms":{"type":"integer","minimum":0,"maximum":2500,"description":"Wait locally for visible change since the last full image."},
                    "wait_ms":{"type":"integer","minimum":0,"maximum":10000},
                    "x": { "type": "number", "description": "Horizontal viewport origin (top-left if bounds supplied, else focal point)" },
                    "y": { "type": "number", "description": "Vertical viewport origin (top-left if bounds supplied, else focal point)" },
                    "width": { "type": "number", "description": "Sub-region horizontal span in px (default 320)" },
                    "height": { "type": "number", "description": "Sub-region vertical span in px (default 220)" },
                    "coord_space": { "type": "string", "enum": ["screenshot", "viewport"], "description": "Coordinate basis: 'screenshot' (default) or 'viewport' CSS px" },
                    "zoom": { "type": "number", "description": "Magnification factor 1.0..4.0 (default 2.5 for sub-region)" },
                    "grid_overlay": { "type": "boolean", "description": "Overlay pixel ruler lines for click accuracy (default false)" },
                    "image_path": { "type": "string", "description": "Saved web frame file to magnify directly instead of live rendering" },
                    "tab_id": { "type": "string", "description": "Target browser tab id" },
                    "profile": { "type": "string", "description": "Isolated browser profile id" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let out_dir = ctx.data_dir.join("screenshots");
            let x = args.get("x").and_then(|v| v.as_f64());
            let y = args.get("y").and_then(|v| v.as_f64());
            let width = args
                .get("width")
                .and_then(|v| v.as_f64())
                .filter(|&v| v > 0.0);
            let height = args
                .get("height")
                .and_then(|v| v.as_f64())
                .filter(|&v| v > 0.0);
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
                    .unwrap_or(false);
                return match zoom_image_file(&src, &out_dir, cx, cy, width, height, zoom, grid) {
                    Ok(v) => v,
                    Err(e) => json!({ "success": false, "error": e }),
                };
            }

            let driver = match resolve_driver_for(&self.driver, &args, ctx) {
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
            if (args.get("x").is_some() || args.get("y").is_some()) && (x.is_none() || y.is_none())
            {
                return json!({"success":false,"error":"Supply both crop coordinates."});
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
                .unwrap_or(false);

            let mut res = if region.is_some() || grid_overlay {
                driver
                    .screenshot_with_options(out_dir.clone(), region, grid_overlay)
                    .await
            } else {
                driver.screenshot(out_dir.clone()).await
            };
            let wait = args["wait_for_change_ms"].as_u64().unwrap_or(0).min(2500);
            let start = std::time::Instant::now();
            while x.is_none()
                && !grid_overlay
                && wait > 0
                && start.elapsed().as_millis() < u128::from(wait)
                && res.as_ref().is_ok_and(|v| v["visual_change"] == false)
                && gestu_llm::control::TURN.try_with(|_| ()).is_ok()
            {
                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                if let Err(e) = crate::control::check() {
                    return json!({"success":false,"error":e});
                }
                res = driver.screenshot(out_dir.clone()).await;
            }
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
            description:
                "Manage browser tabs and isolated user profiles (separate cookies/storage).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "new", "switch", "close", "list_profiles", "new_profile", "switch_profile", "purge_profile", "delete_profile", "purge_subagent_profiles"],
                        "description": "Operation (default 'list'). `purge_profile`/`delete_profile`/`purge_subagent_profiles` are destructive and require user approval."
                    },
                    "url": { "type": "string", "description": "URL for action='new'" },
                    "index": { "type": "integer", "description": "1-based tab index for 'switch'/'close'" },
                    "tab_id": { "type": "string", "description": "Tab id for 'switch'/'close'" },
                    "profile": { "type": "string", "description": "Profile id (or 'all' with action='list')" },
                    "label": { "type": "string", "description": "Display name for action='new_profile'" }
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
            let driver = match resolve_driver_for(&driver_override, &args, ctx) {
                Ok(d) => d,
                Err(e) => return e,
            };
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| {
                    matches!(
                        s.as_str(),
                        "list"
                            | "new"
                            | "switch"
                            | "close"
                            | "list_profiles"
                            | "new_profile"
                            | "switch_profile"
                            | "purge_profile"
                            | "delete_profile"
                            | "purge_subagent_profiles"
                    )
                })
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
            let profile = match args
                .get("profile")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(raw) => match sanitize_browser_profile_id(raw) {
                    Some(clean) => Some(clean),
                    None => {
                        return json!({
                            "success": false,
                            "error": format!("Invalid browser profile id '{raw}'. Use letters, digits, '-' or '_'.")
                        });
                    }
                },
                None => None,
            };
            let label = args
                .get("label")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            let is_destructive_purge = matches!(
                action.as_str(),
                "purge_profile" | "delete_profile" | "purge_subagent_profiles"
            );
            if is_destructive_purge {
                if ctx.unattended || ctx.subagent_mode.is_some() {
                    return json!({
                        "success": false,
                        "policy_denied": true,
                        "error": "Purging browser profiles is a destructive action that requires interactive user approval and cannot be run unattended or by a subagent."
                    });
                }
                let target_desc = if action == "purge_subagent_profiles" {
                    "All ephemeral subagent browser profiles (sub-*)".to_string()
                } else {
                    let Some(ref p) = profile else {
                        return json!({
                            "success": false,
                            "error": "'profile' is required for purge_profile / delete_profile."
                        });
                    };
                    if p.eq_ignore_ascii_case("default") {
                        return json!({
                            "success": false,
                            "error": "Cannot purge the 'default' browser profile."
                        });
                    }
                    format!(
                        "Browser profile '{p}' (permanently deletes cookies, logins, and WebView2 data)"
                    )
                };
                if let Some(gates) = &ctx.gates {
                    let approved = gates
                        .action
                        .confirm_action_mandatory(
                            DestructiveActionType::HostFileDelete,
                            "Purge browser profile data",
                            target_desc.clone(),
                            vec![
                                ("Action".into(), action.clone()),
                                ("Target".into(), target_desc.clone()),
                                (
                                    "Warning".into(),
                                    "Closes all tabs in the profile and permanently deletes its cookies, logins, cache, and storage on disk.".into(),
                                ),
                            ],
                            format!("browser_profile_purge:{}", profile.as_deref().unwrap_or("subagents")),
                            ctx.conversation_id.clone(),
                        )
                        .await;
                    if !approved {
                        return json!({
                            "success": false,
                            "error": "User declined destructive browser profile purge."
                        });
                    }
                } else {
                    return json!({
                        "success": false,
                        "policy_denied": true,
                        "error": "Cannot purge browser profile without an interactive user approval gate."
                    });
                }
                let profile_action = if action == "purge_subagent_profiles" {
                    "purge_subagents"
                } else {
                    "purge"
                };
                return match driver.manage_profiles(profile_action, profile, label).await {
                    Ok(v) => v,
                    Err(e) => json!({ "success": false, "error": e }),
                };
            }

            if ctx.subagent_mode.is_some()
                && matches!(action.as_str(), "new_profile" | "switch_profile")
            {
                return json!({
                    "success": false,
                    "policy_denied": true,
                    "error": "Subagents are pinned to their assigned browser profile and cannot create or switch browser profiles."
                });
            }

            let is_readonly = matches!(action.as_str(), "list" | "list_profiles");
            if !is_readonly
                && let Err(denied) = confirm_browser_action(
                    ctx,
                    "Manage browser tab or profile",
                    &format!("Browser action: {action}"),
                    vec![
                        ("Action".into(), action.clone()),
                        (
                            "Target".into(),
                            url.clone()
                                .or_else(|| profile.clone())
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

            if matches!(
                action.as_str(),
                "list_profiles" | "new_profile" | "switch_profile"
            ) {
                let profile_action = match action.as_str() {
                    "list_profiles" => "list",
                    "new_profile" => "new",
                    "switch_profile" => "switch",
                    _ => "list",
                };
                return match driver.manage_profiles(profile_action, profile, label).await {
                    Ok(v) => v,
                    Err(e) => json!({ "success": false, "error": e }),
                };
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
            Box::pin(
                async move { Ok(json!({ "success": true, "url": url, "title": "Test Page" })) },
            )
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
        fn hover(
            &self,
            index: Option<usize>,
            selector: Option<String>,
            text: Option<String>,
        ) -> BrowserFuture {
            self.log
                .lock()
                .unwrap()
                .push(format!("hover:{index:?}:{selector:?}:{text:?}"));
            Box::pin(async { Ok(json!({"success":true,"hovered":true})) })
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
            self.log.lock().unwrap().push(format!(
                "scroll:{direction}:{amount}:{index:?}:{selector:?}"
            ));
            Box::pin(async move { Ok(json!({ "success": true, "direction": direction })) })
        }
        fn eval_js(&self, expression: String) -> BrowserFuture {
            self.log.lock().unwrap().push(format!("eval:{expression}"));
            Box::pin(async move { Ok(json!({ "success": true, "result": 42 })) })
        }
        fn screenshot(&self, out_dir: PathBuf) -> BrowserFuture {
            let p = out_dir.join("browser_test.jpg");
            self.log
                .lock()
                .unwrap()
                .push(format!("screenshot:{}", p.display()));
            Box::pin(async move {
                Ok(json!({
                    "success": true,
                    "path": p.display().to_string(),
                    "_inline_image_path": p.display().to_string()
                }))
            })
        }
        fn scoped(&self, target: BrowserTarget) -> Option<Arc<dyn BrowserDriver>> {
            self.log
                .lock()
                .unwrap()
                .push(format!("scoped:{:?}:{:?}", target.profile, target.tab_id));
            None
        }
        fn manage_tabs(
            &self,
            action: &str,
            url: Option<String>,
            tab_id: Option<String>,
            index: Option<usize>,
        ) -> BrowserFuture {
            self.log
                .lock()
                .unwrap()
                .push(format!("tabs:{action}:{url:?}:{tab_id:?}:{index:?}"));
            let act = action.to_string();
            Box::pin(async move {
                Ok(json!({
                    "success": true,
                    "action": act,
                    "tabs": [{ "index": 1, "id": "tab-1", "url": "https://example.com", "active": true }]
                }))
            })
        }
        fn manage_profiles(
            &self,
            action: &str,
            profile: Option<String>,
            label: Option<String>,
        ) -> BrowserFuture {
            self.log
                .lock()
                .unwrap()
                .push(format!("profiles:{action}:{profile:?}:{label:?}"));
            let act = action.to_string();
            Box::pin(async move {
                Ok(json!({
                    "success": true,
                    "action": act,
                    "profile": profile,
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
            subagent_mode: None,
            browser_profile: None,
        }
    }

    #[tokio::test]
    async fn action_observes_once_and_stops_on_timeout() {
        let fake = FakeBrowser::new();
        let ctx = make_ctx();
        let tool = BrowserClickTool::new(Some(fake.clone()));
        for invalid in [
            json!({"x":3}),
            json!({"y":4,"index":1}),
            json!({"x":1,"y":1,"end_y":2}),
        ] {
            assert_eq!(tool.execute(invalid, &ctx).await["success"], false);
        }
        assert!(fake.log.lock().unwrap().is_empty());
        let observed = tool
            .execute(
                json!({"index":1,"expect_text":"Submit","observe":true}),
                &ctx,
            )
            .await;
        assert_eq!(observed["verification"], "expected_text_found");
        assert!(observed["_inline_image_path"].is_string());
        let timeout = tool
            .execute(
                json!({"index":1,"expect_text":"absent","timeout_ms":0}),
                &ctx,
            )
            .await;
        assert_eq!(timeout["verification"], "condition_unconfirmed");
        assert_eq!(timeout["success"], false);
        assert_eq!(
            fake.log
                .lock()
                .unwrap()
                .iter()
                .filter(|s| s.starts_with("click:"))
                .count(),
            2
        );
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
        assert!(
            shot["_inline_image_path"]
                .as_str()
                .unwrap()
                .contains("browser_test.jpg")
        );

        let calls = fake.log.lock().unwrap();
        assert_eq!(calls.len(), 8);
        assert!(
            calls
                .iter()
                .any(|c| c.contains("snapshot:2200:35:Some(\"Submit\"):false"))
        );
        assert!(
            calls
                .iter()
                .any(|c| c
                    .contains("type:None:None:Some(\"Search\"):Some(\"hello\"):true:true:None"))
        );
        assert!(
            calls
                .iter()
                .any(|c| c.contains("type:None:None:None:None:true:false:Some(\"Escape\")"))
        );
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
    async fn element_hover_never_falls_through_to_click() {
        let fake = FakeBrowser::new();
        let ctx = make_ctx();
        let tool = BrowserClickTool::new(Some(fake.clone()));
        for target in [
            json!({"index":6}),
            json!({"text":"Green"}),
            json!({"selector":"#green"}),
        ] {
            let mut args = target.clone();
            args["hover_only"] = json!(true);
            args["observe"] = json!(true);
            let result = tool.execute(args, &ctx).await;
            assert_eq!(result["hovered"], true);
            assert_eq!(tool.execute(target, &ctx).await["success"], true);
        }
        for args in [
            json!({"index":6,"hover_only":"true"}),
            json!({"index":6,"hover_only":true,"double":true}),
            json!({"x":4,"y":5,"end_x":8,"end_y":9,"hover_only":true}),
        ] {
            assert_eq!(tool.execute(args, &ctx).await["success"], false);
        }
        let log = fake.log.lock().unwrap();
        let dispatched: Vec<_> = log
            .iter()
            .filter_map(|s| s.split_once(':').map(|x| x.0))
            .filter(|kind| matches!(*kind, "hover" | "click" | "click_at"))
            .collect();
        assert_eq!(
            dispatched,
            ["hover", "click", "hover", "click", "hover", "click"]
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
        assert!(
            log.iter()
                .any(|e| e == "click_at:420.0,510.0->None,None:screenshot:left:d=false:h=false")
        );
        assert!(
            log.iter().any(|e| e
                == "click_at:100.0,200.0->Some(350.0),Some(200.0):viewport:left:d=false:h=false")
        );
        assert!(log.iter().any(|e| e.contains("Some(\"Ctrl+A\")")));
    }

    #[tokio::test]
    async fn zoom_image_file_crops_upscales_and_draws_coordinate_grid() {
        let dir = std::env::temp_dir().join(format!("gestu-zoom-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let src_path = dir.join("sample.jpg");
        let base = image::RgbImage::from_pixel(640, 480, image::Rgb([30, 50, 70]));
        base.save(&src_path).unwrap();

        let out = zoom_image_file(
            &src_path,
            &dir,
            100.0,
            80.0,
            Some(200.0),
            Some(150.0),
            2.5,
            true,
        )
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
        let edge = zoom_image_file(
            &src_path,
            &dir,
            639.,
            479.,
            Some(100.),
            Some(100.),
            2.,
            false,
        )
        .unwrap();
        assert_eq!(edge["clip_width"], 1);
        assert_eq!(edge["clip_height"], 1);
        let out_file = PathBuf::from(out["_inline_image_path"].as_str().unwrap());
        assert!(out_file.is_file());

        // Large 1080p zoomed crop preserves up to 1920px without being capped at 1280px,
        // while oversized crops still bound cleanly to 1920px.
        let hd_path = dir.join("hd.jpg");
        image::RgbImage::from_pixel(1920, 1080, image::Rgb([15, 25, 35]))
            .save(&hd_path)
            .unwrap();
        let hi_zoom = zoom_image_file(
            &hd_path,
            &dir,
            0.0,
            0.0,
            Some(900.0),
            Some(500.0),
            2.0,
            false,
        )
        .unwrap();
        assert_eq!(hi_zoom["width"], 1800);
        assert_eq!(hi_zoom["height"], 1000);

        let bounded = zoom_image_file(
            &hd_path,
            &dir,
            0.0,
            0.0,
            Some(1200.0),
            Some(800.0),
            3.0,
            false,
        )
        .unwrap();
        assert_eq!(bounded["width"], 1920);
        assert_eq!(bounded["height"], 1280);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn browser_profile_purge_requires_mandatory_approval_even_in_full_access_and_isolates_subagents()
     {
        use crate::gates::ConsentGates;
        use std::time::Duration;

        let fake = FakeBrowser::new();
        let tabs_tool = BrowserTabsTool::new(Some(fake.clone()));
        let nav_tool = BrowserNavigateTool::new(Some(fake.clone()));

        // 1. Fails closed without an interactive gate.
        let ctx_no_gate = make_ctx();
        let no_gate = tabs_tool
            .execute(
                json!({ "action": "purge_profile", "profile": "work" }),
                &ctx_no_gate,
            )
            .await;
        assert_eq!(no_gate["success"], false);
        assert_eq!(no_gate["policy_denied"], true);

        // 2. Rejects purging the built-in `default` profile.
        let mut ctx_full = make_ctx();
        ctx_full.settings.set_full_access_mode(true);
        let gates = Arc::new(ConsentGates::new(ctx_full.settings.clone(), None));
        ctx_full.gates = Some(gates.clone());
        let ctx_full = Arc::new(ctx_full);

        let def_err = tabs_tool
            .execute(
                json!({ "action": "purge_profile", "profile": "default" }),
                &ctx_full,
            )
            .await;
        assert_eq!(def_err["success"], false);
        assert!(def_err["error"].as_str().unwrap().contains("default"));

        // 3. Even under Full Access mode, purge_profile MUST prompt the user interactively!
        let tabs_ref = BrowserTabsTool::new(Some(fake.clone()));
        let ctx_decline = Arc::clone(&ctx_full);
        let h_decline = tokio::spawn(async move {
            tabs_ref
                .execute(
                    json!({ "action": "purge_profile", "profile": "work" }),
                    &ctx_decline,
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        let pending = gates
            .action
            .current_pending()
            .expect("purge_profile MUST prompt even in Full Access mode");
        assert!(pending.title.contains("Purge browser profile"));
        gates.action.resolve(pending.id, false);
        let declined_out = h_decline.await.unwrap();
        assert_eq!(declined_out["success"], false);
        assert!(declined_out["error"].as_str().unwrap().contains("declined"));
        assert!(
            !fake
                .log
                .lock()
                .unwrap()
                .iter()
                .any(|l| l.starts_with("profiles:purge")),
            "declined purge must never invoke driver"
        );

        // 4. Approving the prompt executes the purge.
        let tabs_ref2 = BrowserTabsTool::new(Some(fake.clone()));
        let ctx_approve = Arc::clone(&ctx_full);
        let h_approve = tokio::spawn(async move {
            tabs_ref2
                .execute(json!({ "action": "purge_subagent_profiles" }), &ctx_approve)
                .await
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        let pending2 = gates
            .action
            .current_pending()
            .expect("purge_subagent_profiles MUST prompt interactively");
        gates.action.resolve(pending2.id, true);
        let approved_out = h_approve.await.unwrap();
        assert_eq!(approved_out["success"], true);
        assert!(
            fake.log
                .lock()
                .unwrap()
                .iter()
                .any(|l| l.starts_with("profiles:purge_subagents")),
            "approved purge must invoke driver"
        );

        // 5. Subagents are pinned to their isolated browser_profile and cannot purge or escape.
        let mut sub_ctx = make_ctx();
        sub_ctx.unattended = true;
        sub_ctx.subagent_mode = Some("readonly".into());
        sub_ctx.browser_profile = Some("sub-aabbccdd".into());

        let sub_purge = tabs_tool
            .execute(
                json!({ "action": "purge_profile", "profile": "sub-aabbccdd" }),
                &sub_ctx,
            )
            .await;
        assert_eq!(sub_purge["policy_denied"], true);

        let sub_switch_prof = tabs_tool
            .execute(
                json!({ "action": "switch_profile", "profile": "default" }),
                &sub_ctx,
            )
            .await;
        assert_eq!(sub_switch_prof["policy_denied"], true);

        let sub_escape = nav_tool
            .execute(
                json!({ "url": "https://example.com", "profile": "default" }),
                &sub_ctx,
            )
            .await;
        assert_eq!(sub_escape["policy_denied"], true);

        let sub_own_nav = nav_tool
            .execute(json!({ "url": "https://example.com" }), &sub_ctx)
            .await;
        assert_eq!(sub_own_nav["success"], true);
        assert!(
            fake.log
                .lock()
                .unwrap()
                .iter()
                .any(|l| l == "scoped:Some(\"sub-aabbccdd\"):None"),
            "subagent navigate must auto-scope to its isolated browser_profile"
        );
    }
}
