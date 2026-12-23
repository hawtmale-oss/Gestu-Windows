//! Set-of-Mark (SoM) visual grounding for Windows desktop control.
//!
//! Prunes interactive UI Automation elements, projects physical screen rectangles into
//! captured overview image space, renders monochrome high-contrast corner pill badges
//! (`#111111` fill, `#FFFFFF` 2px border, `#FFFFFF` bold crisp 5x7/scaled bitmap digits)
//! onto a mutable COPY of the captured RGB image (leaving `Frame::pixels()` strictly
//! unannotated for pixel diffing and zoom crops), encodes via WIC JPEG Q86, and binds
//! `MarkTarget` coordinates onto the published `Frame`.

use std::collections::HashSet;

use image::{Rgb, RgbImage};
use serde_json::{Value, json};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::control::{self, Frame, MarkTarget};
use crate::desktop_control::{capture, target};
use crate::registry::ToolContext;

pub const DEFAULT_MAX_MARKS: usize = 45;
pub const MAX_MARKS_CAP: usize = 80;
pub const SOM_JPEG_QUALITY: u8 = 86;

/// Interactive UIA element normalized from cached BFS traversal for SoM pruning & rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawElement {
    pub name: String,
    pub automation_id: String,
    pub control_type: String,
    /// Physical screen bounding rectangle `[x, y, width, height]`.
    pub rect: [i32; 4],
    pub hwnd: usize,
    /// Canonical UIA pattern names (`Invoke`, `SelectionItem`, `Toggle`, `ExpandCollapse`, `Value`, `ScrollItem`).
    pub patterns: Vec<String>,
    pub enabled: bool,
    pub offscreen: bool,
    pub value: Option<String>,
    pub selected: Option<bool>,
    pub toggled: Option<String>,
    pub expanded: Option<bool>,
}

/// Placed image-space pill badge geometry for a Set-of-Mark badge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedPill {
    pub id: u32,
    /// Image-space pill rectangle `[x, y, width, height]`.
    pub pill_rect: [i32; 4],
    /// Image-space element rectangle `[x, y, width, height]`.
    pub element_rect: [i32; 4],
    /// Image-space element center `[cx, cy]`.
    pub element_center: [i32; 2],
}

/// Complete Set-of-Mark output produced alongside the annotated image copy.
#[derive(Debug, Clone)]
pub struct SomOutput {
    pub marks: Vec<MarkTarget>,
    pub pills: Vec<PlacedPill>,
    pub legend: String,
}

/// Canonicalizes a UIA pattern string (either PascalCase or lowercase shorthand)
/// into its canonical UIA pattern name.
pub fn canonicalize_pattern_name(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "invoke" => Some("Invoke"),
        "select" | "selectionitem" | "selection_item" => Some("SelectionItem"),
        "toggle" => Some("Toggle"),
        "expand" | "collapse" | "expandcollapse" | "expand_collapse" => Some("ExpandCollapse"),
        "value" => Some("Value"),
        "scroll" | "scrollitem" | "scroll_item" => Some("ScrollItem"),
        _ => None,
    }
}

/// Determines the zero-hijack UIA action to auto-promote a standard single left-click
/// on a `MarkTarget` to, if its supported UIA patterns permit direct invocation.
/// Accepts both PascalCase (`"Invoke"`, `"SelectionItem"`, `"Toggle"`, `"ExpandCollapse"`)
/// and lowercase (`"invoke"`, `"select"`, `"toggle"`, `"expand"`) pattern names.
pub fn preferred_uia_action(control_type: &str, patterns: &[String]) -> Option<&'static str> {
    let mut has_invoke = false;
    let mut has_select = false;
    let mut has_toggle = false;
    let mut has_expand = false;

    for p in patterns {
        match p.trim().to_ascii_lowercase().as_str() {
            "invoke" => has_invoke = true,
            "select" | "selectionitem" | "selection_item" => has_select = true,
            "toggle" => has_toggle = true,
            "expand" | "expandcollapse" | "expand_collapse" => has_expand = true,
            _ => {}
        }
    }

    let ct = control_type.trim();
    if ct.eq_ignore_ascii_case("CheckBox") && has_toggle {
        return Some("toggle");
    }
    if (ct.eq_ignore_ascii_case("TabItem")
        || ct.eq_ignore_ascii_case("RadioButton")
        || ct.eq_ignore_ascii_case("ListItem")
        || ct.eq_ignore_ascii_case("TreeItem"))
        && has_select
    {
        return Some("select");
    }
    if ct.eq_ignore_ascii_case("ComboBox") && has_expand {
        return Some("expand");
    }

    if has_invoke {
        Some("invoke")
    } else if has_select {
        Some("select")
    } else if has_toggle {
        Some("toggle")
    } else if has_expand {
        Some("expand")
    } else {
        None
    }
}

/// Converts the `"controls"` array produced by `desktop_ui_tree` / `target::read`
/// into `RawElement` records for Set-of-Mark pruning.
pub fn elements_from_ui_tree(tree: &Value, hwnd: usize) -> Vec<RawElement> {
    let Some(arr) = tree.get("controls").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for c in arr {
        let Some(rect_arr) = c.get("rect").and_then(Value::as_array) else {
            continue;
        };
        if rect_arr.len() != 4 {
            continue;
        }
        let (Some(x), Some(y), Some(w), Some(h)) = (
            rect_arr[0].as_i64().and_then(|n| i32::try_from(n).ok()),
            rect_arr[1].as_i64().and_then(|n| i32::try_from(n).ok()),
            rect_arr[2].as_i64().and_then(|n| i32::try_from(n).ok()),
            rect_arr[3].as_i64().and_then(|n| i32::try_from(n).ok()),
        ) else {
            continue;
        };
        let mut patterns = Vec::new();
        if let Some(pats) = c.get("patterns").and_then(Value::as_array) {
            for p in pats.iter().filter_map(Value::as_str) {
                if let Some(canon) = canonicalize_pattern_name(p)
                    && !patterns.iter().any(|existing| existing == canon)
                {
                    patterns.push(canon.to_string());
                }
            }
        }
        let toggled = match c.get("toggled") {
            Some(Value::Bool(true)) => Some("on".to_string()),
            Some(Value::Bool(false)) => Some("off".to_string()),
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        };
        out.push(RawElement {
            name: c["name"].as_str().unwrap_or("").to_string(),
            automation_id: c["automation_id"].as_str().unwrap_or("").to_string(),
            control_type: c["type"].as_str().unwrap_or("Control").to_string(),
            rect: [x, y, w, h],
            hwnd,
            patterns,
            enabled: c["enabled"].as_bool().unwrap_or(true),
            offscreen: c["offscreen"].as_bool().unwrap_or(false),
            value: c["value"].as_str().map(str::to_string),
            selected: c["selected"].as_bool(),
            toggled,
            expanded: c["expanded"].as_bool(),
        });
    }
    out
}

fn is_direct_som_control_type(ct: &str) -> bool {
    matches!(
        ct,
        "Button"
            | "Edit"
            | "ComboBox"
            | "ListItem"
            | "TabItem"
            | "TreeItem"
            | "MenuItem"
            | "CheckBox"
            | "RadioButton"
            | "Hyperlink"
            | "Slider"
            | "SplitButton"
            | "HeaderItem"
            | "Spinner"
            | "Calendar"
            | "DataItem"
            | "Thumb"
    )
}

fn is_container_wrapper_type(ct: &str) -> bool {
    matches!(
        ct,
        "Window"
            | "Pane"
            | "Group"
            | "ToolBar"
            | "MenuBar"
            | "Menu"
            | "Tab"
            | "List"
            | "Tree"
            | "Table"
            | "DataGrid"
            | "Header"
            | "TitleBar"
            | "StatusBar"
            | "ScrollBar"
            | "Separator"
            | "ToolTip"
            | "AppBar"
    )
}

fn has_direct_action_pattern(patterns: &[String]) -> bool {
    patterns.iter().any(|p| {
        matches!(
            p.trim().to_ascii_lowercase().as_str(),
            "invoke"
                | "select"
                | "selectionitem"
                | "selection_item"
                | "toggle"
                | "expand"
                | "expandcollapse"
                | "expand_collapse"
                | "value"
        )
    })
}

fn parse_query_terms(query: Option<&str>) -> Vec<String> {
    query
        .map(|raw| {
            raw.split(['|', ','])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
                .collect()
        })
        .unwrap_or_default()
}

fn rect_overlap_area_f64(a: [f64; 4], b: [f64; 4]) -> f64 {
    let ix = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
    let iy = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
    if ix <= 0.0 || iy <= 0.0 {
        0.0
    } else {
        ix * iy
    }
}

fn rect_iou(a: [i32; 4], b: [i32; 4]) -> f64 {
    let af = a.map(f64::from);
    let bf = b.map(f64::from);
    let inter = rect_overlap_area_f64(af, bf);
    if inter <= 0.0 {
        return 0.0;
    }
    let union = (af[2] * af[3]) + (bf[2] * bf[3]) - inter;
    if union <= 0.0 { 0.0 } else { inter / union }
}

fn element_richness_score(el: &RawElement) -> i32 {
    let mut score = 0;
    if preferred_uia_action(&el.control_type, &el.patterns).is_some() {
        score += 40;
    } else if has_direct_action_pattern(&el.patterns) {
        score += 25;
    }
    if is_direct_som_control_type(&el.control_type) {
        score += 25;
    }
    if !el.name.trim().is_empty() {
        score += 15;
    }
    if !el.automation_id.trim().is_empty() {
        score += 10;
    }
    if matches!(el.control_type.as_str(), "Custom" | "Pane" | "Group" | "Text") {
        score -= 10;
    }
    score
}

fn elements_are_duplicate_wrappers(a: &RawElement, b: &RawElement) -> bool {
    let iou = rect_iou(a.rect, b.rect);
    if iou >= 0.80 {
        return true;
    }
    let acx = a.rect[0] + a.rect[2] / 2;
    let acy = a.rect[1] + a.rect[3] / 2;
    let bcx = b.rect[0] + b.rect[2] / 2;
    let bcy = b.rect[1] + b.rect[3] / 2;
    let center_near = (acx - bcx).abs() <= 5 && (acy - bcy).abs() <= 5;
    let size_near = (a.rect[2] - b.rect[2]).abs() <= 8 && (a.rect[3] - b.rect[3]).abs() <= 8;
    if center_near && size_near {
        return true;
    }
    if (acx - bcx).abs() <= 3
        && (acy - bcy).abs() <= 3
        && !a.name.trim().is_empty()
        && a.name.trim().eq_ignore_ascii_case(b.name.trim())
    {
        return true;
    }
    false
}

/// Prunes invisible, zero-size, offscreen, non-interactive, and duplicate wrapper UIA elements,
/// filters by optional `query`, sorts in reading order, and caps at `max_marks` (1..=80).
pub fn prune_and_rank_elements(
    elements: &[RawElement],
    frame_source: [f64; 4],
    max_marks: usize,
    include_offscreen: bool,
    query: Option<&str>,
) -> Vec<RawElement> {
    let cap = max_marks.clamp(1, MAX_MARKS_CAP);
    let frame_area = (frame_source[2] * frame_source[3]).max(1.0);
    let query_terms = parse_query_terms(query);

    let mut kept: Vec<RawElement> = Vec::new();
    for el in elements {
        if !el.enabled {
            continue;
        }
        let [rx, ry, rw, rh] = el.rect;
        if rw < 6 || rh < 6 {
            continue;
        }
        if el.offscreen && !include_offscreen {
            continue;
        }

        // Element must meaningfully intersect the captured frame.
        let elem_f = [f64::from(rx), f64::from(ry), f64::from(rw), f64::from(rh)];
        let visible_overlap = rect_overlap_area_f64(elem_f, frame_source);
        if visible_overlap < 16.0 {
            continue;
        }

        let direct_role = is_direct_som_control_type(&el.control_type);
        let direct_pat = has_direct_action_pattern(&el.patterns);
        if !direct_role && !direct_pat {
            continue;
        }
        if is_container_wrapper_type(&el.control_type) && !direct_pat {
            continue;
        }
        let elem_area = f64::from(rw) * f64::from(rh);
        let is_editable_doc = matches!(el.control_type.as_str(), "Edit" | "Document") && direct_pat;
        if !is_editable_doc && elem_area > frame_area * 0.85 {
            continue;
        }

        if !query_terms.is_empty() {
            let name_l = el.name.to_ascii_lowercase();
            let id_l = el.automation_id.to_ascii_lowercase();
            let ct_l = el.control_type.to_ascii_lowercase();
            let val_l = el
                .value
                .as_deref()
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            let hit = query_terms.iter().any(|q| {
                name_l.contains(q) || id_l.contains(q) || ct_l.contains(q) || val_l.contains(q)
            });
            if !hit {
                continue;
            }
        }

        // Deduplicate overlapping wrapper controls, keeping the richer / tighter control.
        if let Some(existing_idx) = kept
            .iter()
            .position(|prev| elements_are_duplicate_wrappers(prev, el))
        {
            let prev = &kept[existing_idx];
            let prev_score = element_richness_score(prev);
            let cur_score = element_richness_score(el);
            let prev_area = i64::from(prev.rect[2]) * i64::from(prev.rect[3]);
            let cur_area = i64::from(rw) * i64::from(rh);
            if cur_score > prev_score || (cur_score == prev_score && cur_area < prev_area) {
                kept[existing_idx] = el.clone();
            }
        } else {
            kept.push(el.clone());
        }
    }

    // Sort in clean reading order (top-to-bottom quantized in 14px rows, then left-to-right).
    kept.sort_by_key(|el| {
        let row = el.rect[1].div_euclid(14);
        let area = i64::from(el.rect[2]) * i64::from(el.rect[3]);
        (row, el.rect[0], area)
    });
    kept.truncate(cap);
    kept
}

/// Projects a physical screen rectangle `[x, y, w, h]` into captured image space `[ix, iy, iw, ih]`.
pub fn project_rect_to_image(
    rect: [i32; 4],
    frame_source: [f64; 4],
    image_dims: [u32; 2],
) -> Option<[i32; 4]> {
    let [sx, sy, sw, sh] = frame_source;
    let [img_w, img_h] = image_dims;
    if sw <= 0.0 || sh <= 0.0 || img_w == 0 || img_h == 0 {
        return None;
    }
    let scale_x = f64::from(img_w) / sw;
    let scale_y = f64::from(img_h) / sh;

    let x0 = ((f64::from(rect[0]) - sx) * scale_x).round() as i32;
    let y0 = ((f64::from(rect[1]) - sy) * scale_y).round() as i32;
    let x1 = ((f64::from(rect[0] + rect[2]) - sx) * scale_x).round() as i32;
    let y1 = ((f64::from(rect[1] + rect[3]) - sy) * scale_y).round() as i32;

    let cx0 = x0.clamp(0, img_w as i32);
    let cy0 = y0.clamp(0, img_h as i32);
    let cx1 = x1.clamp(0, img_w as i32);
    let cy1 = y1.clamp(0, img_h as i32);
    let w = cx1 - cx0;
    let h = cy1 - cy0;
    if w <= 0 || h <= 0 {
        return None;
    }
    Some([cx0, cy0, w, h])
}

/// 5x7 bold crisp bitmap glyphs for ASCII digits `'0'..='9'`.
/// Each byte's lower 5 bits represent columns left-to-right (bit 4 = leftmost, bit 0 = rightmost).
fn digit_glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        _ => [0; 7],
    }
}

fn pill_metrics(id: u32, image_dims: [u32; 2]) -> (i32, i32, i32, i32, i32, i32) {
    let digits = if id >= 100 {
        3
    } else if id >= 10 {
        2
    } else {
        1
    };
    let scale = if image_dims[0].max(image_dims[1]) >= 720 {
        2
    } else {
        1
    };
    let border = 2;
    let pad_x = if scale >= 2 { 4 } else { 2 };
    let pad_y = if scale >= 2 { 3 } else { 2 };
    let spacing = if scale >= 2 { 2 } else { 1 };
    let text_w = digits * (5 * scale) + (digits - 1) * spacing;
    let text_h = 7 * scale;
    let pw = text_w + pad_x * 2 + border * 2;
    let ph = text_h + pad_y * 2 + border * 2;
    (pw, ph, scale, border, pad_x, pad_y)
}

fn rects_overlap_area_padded(a: [i32; 4], b: [i32; 4], pad: i32) -> i64 {
    let ax0 = a[0] - pad;
    let ay0 = a[1] - pad;
    let ax1 = a[0] + a[2] + pad;
    let ay1 = a[1] + a[3] + pad;
    let bx0 = b[0];
    let by0 = b[1];
    let bx1 = b[0] + b[2];
    let by1 = b[1] + b[3];
    let ix = (ax1.min(bx1) - ax0.max(bx0)).max(0) as i64;
    let iy = (ay1.min(by1) - ay0.max(by0)).max(0) as i64;
    ix * iy
}

fn rect_contains_point(r: [i32; 4], pt: [i32; 2]) -> bool {
    pt[0] >= r[0] && pt[0] < r[0] + r[2] && pt[1] >= r[1] && pt[1] < r[1] + r[3]
}

/// Computes collision-avoiding exterior-corner pill positions for all projected elements.
/// Never occludes the center of small `<40px` elements when a non-occluding slot exists,
/// and prevents pill-to-pill overlap across dense toolbars and grids.
pub fn place_pills(img_rects: &[(u32, [i32; 4])], image_dims: [u32; 2]) -> Vec<PlacedPill> {
    let img_w = image_dims[0] as i32;
    let img_h = image_dims[1] as i32;
    if img_w <= 0 || img_h <= 0 || img_rects.is_empty() {
        return Vec::new();
    }

    let centers: Vec<([i32; 2], bool)> = img_rects
        .iter()
        .map(|(_, r)| ([r[0] + r[2] / 2, r[1] + r[3] / 2], r[2] < 40 || r[3] < 40))
        .collect();

    let mut placed: Vec<PlacedPill> = Vec::with_capacity(img_rects.len());

    for (idx, &(id, elem_rect)) in img_rects.iter().enumerate() {
        let [ex, ey, ew, eh] = elem_rect;
        let (pw, ph, _, _, _, _) = pill_metrics(id, image_dims);
        let pw = pw.min(img_w);
        let ph = ph.min(img_h);
        let own_center = centers[idx].0;
        let is_small = centers[idx].1;

        let mut candidates: Vec<(i32, i32)> = Vec::with_capacity(32);
        if is_small {
            // Strictly prioritize exterior corners around small (<40px) icons so their center
            // glyph/number is never obscured.
            candidates.extend_from_slice(&[
                (ex, ey - ph - 1),
                (ex + (ew - pw) / 2, ey - ph - 1),
                (ex + ew - pw, ey - ph - 1),
                (ex - pw - 2, ey + (eh - ph) / 2),
                (ex + ew + 2, ey + (eh - ph) / 2),
                (ex, ey + eh + 1),
                (ex + (ew - pw) / 2, ey + eh + 1),
                (ex + ew - pw, ey + eh + 1),
                (ex - pw - 1, ey - ph - 1),
                (ex + ew + 1, ey - ph - 1),
                (ex - pw - 1, ey + eh + 1),
                (ex + ew + 1, ey + eh + 1),
            ]);
        } else {
            // Larger controls: prefer exterior top-left, then snug top-left corner, then other
            // exterior corners, avoiding centered button text/numbers.
            candidates.extend_from_slice(&[
                (ex, ey - ph - 1),
                (ex - 2, ey - ph / 2),
                (ex + 1, ey + 1),
                (ex + ew - pw, ey - ph - 1),
                (ex - pw - 2, ey),
                (ex, ey + eh + 1),
                (ex + ew - pw - 1, ey + 1),
                (ex + ew + 2, ey),
                (ex + ew - pw, ey + eh + 1),
                (ex - pw - 1, ey - ph - 1),
                (ex + ew + 1, ey - ph - 1),
            ]);
        }

        // Dense-cluster radial fallback nudges around the element.
        let step_x = pw + 2;
        let step_y = ph + 2;
        for ring in 1..=3i32 {
            candidates.push((ex + ring * step_x, ey - ph - 1));
            candidates.push((ex - ring * step_x, ey - ph - 1));
            candidates.push((ex + ring * step_x, ey + eh + 1));
            candidates.push((ex - ring * step_x, ey + eh + 1));
            candidates.push((ex, ey - ph - 1 - ring * step_y));
            candidates.push((ex, ey + eh + 1 + ring * step_y));
            candidates.push((ex - pw - 2 - ring * step_x, ey));
            candidates.push((ex + ew + 2 + ring * step_x, ey));
        }

        let max_x = (img_w - pw).max(0);
        let max_y = (img_h - ph).max(0);
        let mut seen = HashSet::with_capacity(candidates.len());

        let mut best_rect = [ex.clamp(0, max_x), ey.clamp(0, max_y), pw, ph];
        let mut best_score = (u8::MAX, i64::MAX, usize::MAX, u8::MAX, usize::MAX, usize::MAX);

        for (priority, (raw_x, raw_y)) in candidates.into_iter().enumerate() {
            let px = raw_x.clamp(0, max_x);
            let py = raw_y.clamp(0, max_y);
            if !seen.insert((px, py)) {
                continue;
            }
            let cand = [px, py, pw, ph];
            let own_occluded = rect_contains_point(cand, own_center);
            let own_small_penalty = u8::from(is_small && own_occluded);
            let own_center_penalty = u8::from(own_occluded);

            let mut pill_overlap = 0i64;
            for p in &placed {
                pill_overlap += rects_overlap_area_padded(cand, p.pill_rect, 2);
            }

            let mut other_small_hits = 0usize;
            let mut other_center_hits = 0usize;
            for (j, &(c_pt, c_small)) in centers.iter().enumerate() {
                if j == idx {
                    continue;
                }
                if rect_contains_point(cand, c_pt) {
                    other_center_hits += 1;
                    if c_small {
                        other_small_hits += 1;
                    }
                }
            }

            let score = (
                own_small_penalty,
                pill_overlap,
                other_small_hits,
                own_center_penalty,
                other_center_hits,
                priority,
            );
            if score < best_score {
                best_score = score;
                best_rect = cand;
                if own_small_penalty == 0
                    && pill_overlap == 0
                    && other_small_hits == 0
                    && own_center_penalty == 0
                    && other_center_hits == 0
                {
                    break;
                }
            }
        }

        placed.push(PlacedPill {
            id,
            pill_rect: best_rect,
            element_rect: elem_rect,
            element_center: own_center,
        });
    }

    placed
}

/// Draws monochrome high-contrast corner pill badges (`#111111` solid fill, `#FFFFFF` 2px border,
/// `#FFFFFF` crisp bold 5x7/scaled bitmap digits) onto `img`.
pub fn render_pills_onto_rgb(img: &mut RgbImage, pills: &[PlacedPill]) {
    let (img_w, img_h) = img.dimensions();
    if img_w == 0 || img_h == 0 || pills.is_empty() {
        return;
    }

    const FILL: Rgb<u8> = Rgb([0x11, 0x11, 0x11]);
    const BORDER: Rgb<u8> = Rgb([0xFF, 0xFF, 0xFF]);
    const TEXT: Rgb<u8> = Rgb([0xFF, 0xFF, 0xFF]);

    for pill in pills {
        let [px, py, pw, ph] = pill.pill_rect;
        if pw <= 4 || ph <= 4 {
            continue;
        }
        let (_, _, scale, border, _, _) = pill_metrics(pill.id, [img_w, img_h]);

        // Draw rounded monochrome pill (2px #FFFFFF border + #111111 solid interior).
        for dy in 0..ph {
            let y = py + dy;
            if y < 0 || y >= img_h as i32 {
                continue;
            }
            for dx in 0..pw {
                let x = px + dx;
                if x < 0 || x >= img_w as i32 {
                    continue;
                }
                // Trim outer 1px corners for a sleek pill silhouette.
                let at_corner = (dx == 0 || dx == pw - 1) && (dy == 0 || dy == ph - 1);
                if at_corner {
                    continue;
                }
                let dist_edge = dx.min(pw - 1 - dx).min(dy).min(ph - 1 - dy);
                let is_inner_corner =
                    (dx == 1 || dx == pw - 2) && (dy == 1 || dy == ph - 2);
                let color = if dist_edge < border || is_inner_corner {
                    BORDER
                } else {
                    FILL
                };
                img.put_pixel(x as u32, y as u32, color);
            }
        }

        // Render centered crisp 5x7 scaled bitmap digits in #FFFFFF.
        let label = pill.id.to_string();
        let spacing = if scale >= 2 { 2 } else { 1 };
        let digit_w = 5 * scale;
        let text_w = (label.len() as i32) * digit_w + ((label.len() as i32) - 1) * spacing;
        let text_h = 7 * scale;
        let start_x = px + (pw - text_w) / 2;
        let start_y = py + (ph - text_h) / 2;

        for (ci, ch) in label.chars().enumerate() {
            let rows = digit_glyph_5x7(ch);
            let gx0 = start_x + (ci as i32) * (digit_w + spacing);
            for (ry, bits) in rows.iter().enumerate() {
                for rx in 0..5i32 {
                    if (bits & (1 << (4 - rx))) != 0 {
                        for sy in 0..scale {
                            for sx in 0..scale {
                                let tx = gx0 + rx * scale + sx;
                                let ty = start_y + (ry as i32) * scale + sy;
                                if tx >= 0 && tx < img_w as i32 && ty >= 0 && ty < img_h as i32 {
                                    img.put_pixel(tx as u32, ty as u32, TEXT);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Serializes a single Set-of-Mark element compactly, omitting empty/null/default fields
/// (`automation_id` when empty, `name` when empty, `value` when empty, `hint` when empty,
/// `patterns` when empty, `enabled` when `true`, `focused` when `false`, `offscreen` when `false`)
/// while preserving `id`, `type`, `rect`, `center`, and all non-empty attributes.
pub fn serialize_mark_compact(
    mark: &MarkTarget,
    value: Option<&str>,
    hint: Option<&str>,
    enabled: bool,
    focused: bool,
) -> Value {
    let mut obj = serde_json::Map::with_capacity(8);
    obj.insert("id".into(), json!(mark.id));
    obj.insert("type".into(), json!(mark.control_type));
    if !mark.name.is_empty() {
        obj.insert("name".into(), json!(mark.name));
    }
    obj.insert("rect".into(), json!(mark.rect));
    obj.insert("center".into(), json!(mark.center));
    if !mark.automation_id.trim().is_empty() {
        obj.insert("automation_id".into(), json!(mark.automation_id.trim()));
    }
    if let Some(v) = value.map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("value".into(), json!(v));
    }
    if let Some(h) = hint.map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("hint".into(), json!(h));
    }
    if !mark.patterns.is_empty() {
        obj.insert("patterns".into(), json!(mark.patterns));
    }
    if !enabled {
        obj.insert("enabled".into(), json!(false));
    }
    if focused {
        obj.insert("focused".into(), json!(true));
    }
    if mark.offscreen {
        obj.insert("offscreen".into(), json!(true));
    }
    Value::Object(obj)
}

/// Serializes a slice of `MarkTarget`s using [`serialize_mark_compact`].
pub fn serialize_marks_compact(marks: &[MarkTarget]) -> Vec<Value> {
    marks
        .iter()
        .map(|m| serialize_mark_compact(m, None, None, true, false))
        .collect()
}

/// Formats a compact single-line-per-mark legend for LLM consumption:
/// `[1] Button "Performance"`
/// `[2] TabItem "Details" (selected)`
pub fn format_marks_legend(items: &[(u32, &RawElement)]) -> String {
    let mut lines = Vec::with_capacity(items.len());
    for &(id, el) in items {
        let trimmed_name = el.name.trim();
        let label = if !trimmed_name.is_empty() {
            let short: String = trimmed_name.chars().take(60).collect();
            let escaped = short.replace('"', "'");
            format!("\"{escaped}\"")
        } else if !el.automation_id.trim().is_empty() {
            let short: String = el.automation_id.trim().chars().take(40).collect();
            format!("#{short}")
        } else {
            "(unlabeled)".to_string()
        };

        let mut line = format!("[{id}] {} {label}", el.control_type);
        if let Some(val) = el.value.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let short_val: String = val.chars().take(40).collect();
            line.push_str(&format!(" value=\"{}\"", short_val.replace('"', "'")));
        }
        if el.selected == Some(true) {
            line.push_str(" (selected)");
        }
        if let Some(t) = el.toggled.as_deref() {
            line.push_str(&format!(" ({t})"));
        }
        if let Some(exp) = el.expanded {
            line.push_str(if exp { " (expanded)" } else { " (collapsed)" });
        }
        if el.offscreen {
            line.push_str(" (offscreen)");
        }
        lines.push(line);
    }
    lines.join("\n")
}

/// Produces an annotated COPY of `raw` resized to `target_dims`, along with pruned `MarkTarget`s,
/// `PlacedPill` rectangles, and the compact `marks_legend`. Never mutates `raw`.
pub fn annotate_image_copy(
    raw: &RgbImage,
    target_dims: [u32; 2],
    frame_source: [f64; 4],
    elements: &[RawElement],
    max_marks: usize,
    include_offscreen: bool,
    query: Option<&str>,
) -> (RgbImage, SomOutput) {
    let mut annotated = if raw.dimensions() == (target_dims[0], target_dims[1]) {
        raw.clone()
    } else {
        image::imageops::resize(
            raw,
            target_dims[0].max(1),
            target_dims[1].max(1),
            image::imageops::FilterType::Triangle,
        )
    };

    let pruned = prune_and_rank_elements(
        elements,
        frame_source,
        max_marks,
        include_offscreen,
        query,
    );

    let mut marks = Vec::with_capacity(pruned.len());
    let mut img_rects = Vec::with_capacity(pruned.len());
    let mut legend_refs: Vec<(u32, &RawElement)> = Vec::with_capacity(pruned.len());

    let mut next_id = 1u32;
    for el in &pruned {
        let Some(img_rect) = project_rect_to_image(el.rect, frame_source, target_dims) else {
            continue;
        };
        let id = next_id;
        next_id += 1;

        let cx = el.rect[0] + el.rect[2] / 2;
        let cy = el.rect[1] + el.rect[3] / 2;
        marks.push(MarkTarget {
            id,
            rect: el.rect,
            center: [cx, cy],
            hwnd: el.hwnd,
            name: el.name.clone(),
            automation_id: el.automation_id.clone(),
            control_type: el.control_type.clone(),
            patterns: el.patterns.clone(),
            offscreen: el.offscreen,
        });
        img_rects.push((id, img_rect));
        legend_refs.push((id, el));
    }

    let pills = place_pills(&img_rects, target_dims);
    render_pills_onto_rgb(&mut annotated, &pills);
    let legend = format_marks_legend(&legend_refs);

    (
        annotated,
        SomOutput {
            marks,
            pills,
            legend,
        },
    )
}

/// High-level Set-of-Mark observation entrypoint backing `desktop_observe`,
/// `desktop_screenshot(annotate=true)`, and `desktop_act` post-action / recovery views.
pub async fn observe(
    args: Value,
    ctx: &ToolContext,
    baseline_override: Option<crate::tracking::Thumbnail>,
) -> Result<Value, String> {
    if !ctx.settings.is_tool_enabled("desktop_screenshot", true) {
        return Err("Desktop screenshots disabled".into());
    }

    let annotate = args["annotate"].as_bool().unwrap_or(true);
    let max_marks = args["max_marks"]
        .as_u64()
        .unwrap_or(DEFAULT_MAX_MARKS as u64)
        .clamp(1, MAX_MARKS_CAP as u64) as usize;
    let include_offscreen = args["include_offscreen"].as_bool().unwrap_or(false);
    let query = args["query"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let explicit_settle = args.get("settle").and_then(Value::as_bool);
    let explicit_settle_ms = args.get("settle_ms").and_then(Value::as_u64);
    let should_settle = match explicit_settle {
        Some(false) => false,
        Some(true) => true,
        None => explicit_settle_ms.is_some_and(|ms| ms > 0) || baseline_override.is_some(),
    };
    let settle_ms = explicit_settle_ms.unwrap_or(500).min(3000);
    let wait_change_ms = args["wait_for_change_ms"]
        .as_u64()
        .unwrap_or(250)
        .min(3000);

    // Resolve explicit window selector (including process_name) upfront so capture::shot and UIA
    // inspect the exact same window.
    let has_window_selector = args.get("window_id").is_some()
        || args.get("window_title").is_some()
        || args.get("process_name").is_some();
    let selected_win = if has_window_selector {
        Some(target::select(&args, ctx)?)
    } else {
        None
    };

    let mut shot_args = args.clone();
    if let Some(obj) = shot_args.as_object_mut() {
        if let Some(win) = &selected_win {
            obj.remove("process_name");
            obj.remove("window_title");
            obj.insert("window_id".into(), json!(win.id));
        }
        if !should_settle {
            obj.remove("settle");
            obj.remove("settle_ms");
        }
    }

    let mut out = if should_settle {
        capture::wait_for_surface_settle(
            &shot_args,
            ctx,
            baseline_override,
            wait_change_ms,
            settle_ms,
        )
        .await?
    } else {
        capture::shot(&shot_args, ctx).await?
    };

    // Resolve window metadata for the response and UIA target.
    let uia_win = if let Some(win) = selected_win {
        Some(win)
    } else {
        let fg = unsafe { GetForegroundWindow() };
        if !fg.0.is_null()
            && target::is_valid_visible_window(fg)
            && !target::is_own_noactivate_overlay(fg)
        {
            target::register_hwnd(fg, ctx).ok()
        } else {
            None
        }
    };

    let (win_id_str, win_title_str, proc_name_str, elevated) = if let Some(win) = &uia_win {
        (
            Some(win.id.clone()),
            target::window_title(win.handle()),
            target::process_name_for_pid(win.pid).unwrap_or_default(),
            target::is_pid_elevated(win.pid),
        )
    } else {
        (None, String::new(), String::new(), false)
    };

    if let Some(win) = &uia_win {
        crate::input_watch::watch_window(win.hwnd_u64(), &win_title_str);
    }
    if let Some(wid) = &win_id_str {
        out["window_id"] = json!(wid);
    }
    if !win_title_str.is_empty() {
        out["window_title"] = json!(win_title_str);
    }
    if !proc_name_str.is_empty() {
        out["process_name"] = json!(proc_name_str);
    }
    if elevated {
        out["elevated"] = json!(true);
    }

    // Ensure telemetry keys always exist.
    if out.get("visual_diff_pct").is_none() {
        out["visual_diff_pct"] = json!(0.0f64);
    }
    if out.get("settled_ms").is_none() {
        out["settled_ms"] = json!(0u64);
    }

    let is_crop = args.get("x").is_some() || args.get("y").is_some();
    if !annotate || is_crop || !ctx.settings.is_tool_enabled("desktop_ui_tree", true) {
        out["mark_count"] = json!(0usize);
        out["annotated"] = json!(false);
        return Ok(out);
    }

    let sig = capture::stamp();
    let base_frame = Frame::for_crop("desktop", &sig)?;

    let raw_elements = if let Some(win) = &uia_win {
        // Only pass single-term query to UIA BFS; multi-term `|` / `,` queries filter in som.rs.
        let single_query = query
            .as_deref()
            .filter(|q| !q.contains('|') && !q.contains(','));
        let mut uia_args = json!({
            "max_depth": 10,
            "max_elements": 260,
            "interactive_only": true,
            "include_offscreen": include_offscreen,
        });
        if let Some(q) = single_query {
            uia_args["query"] = json!(q);
        }
        match target::read(win, &uia_args, false).await {
            Ok(tree) => elements_from_ui_tree(&tree, win.handle().0 as usize),
            Err(_) => Vec::new(),
        }
    } else {
        Vec::new()
    };

    if raw_elements.is_empty() {
        out["mark_count"] = json!(0usize);
        out["annotated"] = json!(false);
        return Ok(out);
    }

    let old_path = out["path"].as_str().unwrap_or("").to_string();
    let cached_pixels = base_frame.pixels();
    let target_dims = base_frame.image;
    let frame_source = base_frame.source;
    let query_worker = query.clone();
    let old_path_worker = old_path.clone();

    let (jpeg_opt, som_out) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let src_rgb = if let Some(arc_rgb) = cached_pixels {
            arc_rgb
        } else if !old_path_worker.is_empty() && !old_path_worker.starts_with("gestu-frame:") {
            let loaded = image::open(&old_path_worker)
                .map_err(|e| format!("Failed opening captured frame for SoM: {e}"))?
                .to_rgb8();
            std::sync::Arc::new(loaded)
        } else {
            return Ok((
                None,
                SomOutput {
                    marks: Vec::new(),
                    pills: Vec::new(),
                    legend: String::new(),
                },
            ));
        };

        let (annotated_rgb, som_out) = annotate_image_copy(
            &src_rgb,
            target_dims,
            frame_source,
            &raw_elements,
            max_marks,
            include_offscreen,
            query_worker.as_deref(),
        );
        if som_out.marks.is_empty() {
            return Ok((None, som_out));
        }
        let (aw, ah) = annotated_rgb.dimensions();
        let bytes =
            crate::wic_jpeg::encode_jpeg_rgb(annotated_rgb.as_raw(), aw, ah, SOM_JPEG_QUALITY)?;
        Ok((Some(bytes), som_out))
    })
    .await
    .map_err(|e| e.to_string())??;

    if let Some(jpeg_bytes) = jpeg_opt {
        let screenshots_dir = ctx.data_dir.join("screenshots");
        let ann_path = control::put_image(&screenshots_dir, "observe", jpeg_bytes)?;
        if !old_path.is_empty()
            && !old_path.starts_with("gestu-frame:")
            && old_path != ann_path
        {
            let _ = std::fs::remove_file(&old_path);
        }
        out["path"] = json!(ann_path);
        out["_inline_image_path"] = json!(ann_path);

        let mark_count = som_out.marks.len();
        let mut annotated_frame = Frame::new(
            "desktop".into(),
            base_frame.stamp.clone(),
            base_frame.source,
            base_frame.image,
        );
        annotated_frame.window = base_frame.window.clone();
        annotated_frame.inherit(&base_frame);
        annotated_frame.set_marks(som_out.marks);
        annotated_frame.publish(&mut out);

        out["mark_count"] = json!(mark_count);
        if !som_out.legend.is_empty() {
            out["marks_legend"] = json!(som_out.legend);
        }
        out["annotated"] = json!(true);
    } else {
        out["mark_count"] = json!(0usize);
        out["annotated"] = json!(false);
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_el(name: &str, ct: &str, rect: [i32; 4], patterns: &[&str]) -> RawElement {
        RawElement {
            name: name.to_string(),
            automation_id: String::new(),
            control_type: ct.to_string(),
            rect,
            hwnd: 0x1000,
            patterns: patterns.iter().map(|s| (*s).to_string()).collect(),
            enabled: true,
            offscreen: false,
            value: None,
            selected: None,
            toggled: None,
            expanded: None,
        }
    }

    #[test]
    fn pill_collision_avoidance_never_overlaps_pills_or_occludes_small_icon_centers() {
        // Dense row of six tightly packed 28x28 toolbar icons (<40px each!).
        let icons: Vec<(u32, [i32; 4])> = (0..6)
            .map(|i| ((i + 1) as u32, [100 + i * 30, 100, 28, 28]))
            .collect();
        let pills = place_pills(&icons, [1280, 720]);
        assert_eq!(pills.len(), 6);

        // No two pills may overlap at all.
        for i in 0..pills.len() {
            for j in (i + 1)..pills.len() {
                let overlap = rects_overlap_area_padded(pills[i].pill_rect, pills[j].pill_rect, 0);
                assert_eq!(
                    overlap, 0,
                    "pills {} ({:?}) and {} ({:?}) overlapped",
                    pills[i].id, pills[i].pill_rect, pills[j].id, pills[j].pill_rect
                );
            }
        }

        // No pill may occlude the center of any <40px icon!
        for pill in &pills {
            for (_, elem_rect) in &icons {
                let center = [elem_rect[0] + elem_rect[2] / 2, elem_rect[1] + elem_rect[3] / 2];
                assert!(
                    !rect_contains_point(pill.pill_rect, center),
                    "pill {} ({:?}) occluded small icon center {:?}",
                    pill.id,
                    pill.pill_rect,
                    center
                );
            }
        }

        // Edge case: small icon right at top-left corner (0, 0) must still stay in-bounds and avoid center.
        let top_corner = vec![(1, [2, 2, 24, 24])];
        let corner_pills = place_pills(&top_corner, [640, 480]);
        assert_eq!(corner_pills.len(), 1);
        let p = &corner_pills[0];
        assert!(p.pill_rect[0] >= 0 && p.pill_rect[1] >= 0);
        assert!(p.pill_rect[0] + p.pill_rect[2] <= 640);
        assert!(p.pill_rect[1] + p.pill_rect[3] <= 480);
        assert!(
            !rect_contains_point(p.pill_rect, p.element_center),
            "top-left icon center {:?} was occluded by {:?}",
            p.element_center,
            p.pill_rect
        );
    }

    #[test]
    fn annotate_image_copy_keeps_source_pixels_unannotated_and_renders_monochrome_pills() {
        let raw = RgbImage::from_fn(800, 600, |x, y| {
            Rgb([(x % 200) as u8, (y % 200) as u8, 120])
        });
        let raw_snapshot = raw.clone();

        let elements = vec![
            mk_el("Performance", "Button", [120, 140, 140, 36], &["Invoke"]),
            mk_el("Details", "TabItem", [280, 140, 110, 36], &["SelectionItem"]),
            mk_el("Hidden", "Button", [10, 10, 0, 0], &["Invoke"]), // zero-size pruned
            {
                let mut off = mk_el("OffscreenBtn", "Button", [400, 140, 100, 36], &["Invoke"]);
                off.offscreen = true;
                off
            },
            // Duplicate wrapper at same rect as Performance (less rich -> pruned)
            mk_el("Performance", "Custom", [120, 140, 140, 36], &[]),
        ];

        let (annotated, som) = annotate_image_copy(
            &raw,
            [800, 600],
            [0.0, 0.0, 800.0, 600.0],
            &elements,
            45,
            false,
            None,
        );

        // Raw source pixels MUST stay byte-for-byte unannotated!
        assert_eq!(raw.as_raw(), raw_snapshot.as_raw());
        // Annotated copy must differ where pills were painted.
        assert_ne!(annotated.as_raw(), raw.as_raw());

        assert_eq!(som.marks.len(), 2);
        assert_eq!(som.marks[0].id, 1);
        assert_eq!(som.marks[0].name, "Performance");
        assert_eq!(som.marks[0].center, [190, 158]);
        assert_eq!(som.marks[1].id, 2);
        assert_eq!(som.marks[1].name, "Details");
        assert!(som.legend.contains("[1] Button \"Performance\""));
        assert!(som.legend.contains("[2] TabItem \"Details\""));

        // Verify monochrome high-contrast pill colors (#111111 fill & #FFFFFF border/digits) exist inside pill 1.
        let p1 = &som.pills[0].pill_rect;
        let mut saw_fill = false;
        let mut saw_white = false;
        for y in p1[1]..(p1[1] + p1[3]) {
            for x in p1[0]..(p1[0] + p1[2]) {
                let px = annotated.get_pixel(x as u32, y as u32).0;
                if px == [0x11, 0x11, 0x11] {
                    saw_fill = true;
                }
                if px == [0xFF, 0xFF, 0xFF] {
                    saw_white = true;
                }
            }
        }
        assert!(saw_fill, "expected #111111 pill fill in {:?}", p1);
        assert!(saw_white, "expected #FFFFFF pill border/digits in {:?}", p1);

        // Encodes cleanly via WIC JPEG Q86.
        let jpg =
            crate::wic_jpeg::encode_jpeg_rgb(annotated.as_raw(), 800, 600, SOM_JPEG_QUALITY)
                .unwrap();
        assert!(jpg.starts_with(&[0xFF, 0xD8]) && jpg.ends_with(&[0xFF, 0xD9]));
    }

    #[test]
    fn frame_mark_target_resolution_and_uia_auto_promotion_work() {
        let mut frame = Frame::new(
            "desktop".into(),
            "sig".into(),
            [100.0, 50.0, 1920.0, 1080.0],
            [1920, 1080],
        );
        let elements = vec![
            mk_el("Apply", "Button", [300, 200, 100, 32], &["Invoke"]),
            mk_el("Dark Mode", "CheckBox", [300, 250, 120, 28], &["Toggle"]),
            mk_el("Performance", "TabItem", [150, 100, 120, 34], &["SelectionItem"]),
            mk_el("Profile", "ComboBox", [300, 300, 140, 28], &["ExpandCollapse"]),
            mk_el("Search", "Edit", [300, 350, 200, 28], &["Value"]),
        ];
        let raw = RgbImage::new(1920, 1080);
        let (_, som) = annotate_image_copy(
            &raw,
            [1920, 1080],
            frame.source,
            &elements,
            45,
            false,
            None,
        );
        frame.set_marks(som.marks);
        assert_eq!(frame.marks_len(), 5);

        // Reading order: Performance (y=100) -> Apply (y=200) -> Dark Mode (y=250) -> Profile (y=300) -> Search (y=350)
        let m1 = frame.resolve_mark(1).unwrap();
        assert_eq!(m1.name, "Performance");
        assert_eq!(
            preferred_uia_action(&m1.control_type, &m1.patterns),
            Some("select")
        );

        let m2 = frame.resolve_mark(2).unwrap();
        assert_eq!(m2.name, "Apply");
        assert_eq!(
            preferred_uia_action(&m2.control_type, &m2.patterns),
            Some("invoke")
        );

        let m3 = frame.resolve_mark(3).unwrap();
        assert_eq!(m3.name, "Dark Mode");
        assert_eq!(
            preferred_uia_action(&m3.control_type, &m3.patterns),
            Some("toggle")
        );

        let m4 = frame.resolve_mark(4).unwrap();
        assert_eq!(m4.name, "Profile");
        assert_eq!(
            preferred_uia_action(&m4.control_type, &m4.patterns),
            Some("expand")
        );

        let m5 = frame.resolve_mark(5).unwrap();
        assert_eq!(m5.name, "Search");
        assert_eq!(preferred_uia_action(&m5.control_type, &m5.patterns), None);

        // Case-insensitive lowercase patterns also promote properly.
        assert_eq!(
            preferred_uia_action("Button", &["invoke".into()]),
            Some("invoke")
        );
        assert_eq!(
            preferred_uia_action("ListItem", &["select".into()]),
            Some("select")
        );
    }

    #[test]
    fn pruning_caps_at_max_marks_and_supports_multi_term_query() {
        let mut many = Vec::new();
        for i in 0..100 {
            many.push(mk_el(
                &format!("Btn {i}"),
                "Button",
                [20 + (i % 10) * 80, 20 + (i / 10) * 40, 70, 30],
                &["Invoke"],
            ));
        }
        let capped = prune_and_rank_elements(&many, [0.0, 0.0, 1920.0, 1080.0], 120, false, None);
        assert_eq!(capped.len(), MAX_MARKS_CAP);

        let queried = prune_and_rank_elements(
            &many,
            [0.0, 0.0, 1920.0, 1080.0],
            45,
            false,
            Some("btn 3|btn 77"),
        );
        assert!(queried.iter().any(|e| e.name == "Btn 3"));
        assert!(queried.iter().any(|e| e.name == "Btn 77"));
        assert!(!queried.iter().any(|e| e.name == "Btn 50"));
    }

    #[tokio::test]
    async fn turn_session_keeps_frame_pixels_unannotated_while_serving_annotated_jpeg_and_marks() {
        let settings = gestu_storage::settings::AppSettings::new(std::sync::Arc::new(
            gestu_crypto::InMemorySettings::new(),
        ));
        let dir = std::env::temp_dir().join(format!("gestu-som-{}", uuid::Uuid::new_v4()));
        let ctx = crate::tests::test_context(settings, dir.clone());
        let session = gestu_llm::control::Session::new(None, None);

        let raw = RgbImage::from_fn(640, 480, |x, y| {
            Rgb([(x % 180) as u8, (y % 180) as u8, 90])
        });
        let raw_expected = raw.clone();

        gestu_llm::control::TURN
            .scope(session.clone(), async {
                control::scope(&ctx, &json!({}), async {
                    let mut out = json!({});
                    let base = Frame::new(
                        "desktop".into(),
                        "sig-som".into(),
                        [0.0, 0.0, 640.0, 480.0],
                        [640, 480],
                    );
                    base.record(raw.clone(), &mut out);
                    base.clone().publish(&mut out);

                    let elements = vec![mk_el(
                        "Save",
                        "Button",
                        [120, 120, 100, 32],
                        &["Invoke"],
                    )];
                    let src = base.pixels().expect("raw pixels stored on TURN");
                    let (ann_rgb, som) = annotate_image_copy(
                        &src,
                        base.image,
                        base.source,
                        &elements,
                        45,
                        false,
                        None,
                    );
                    assert_eq!(som.marks.len(), 1);
                    let jpg = crate::wic_jpeg::encode_jpeg_rgb(
                        ann_rgb.as_raw(),
                        640,
                        480,
                        SOM_JPEG_QUALITY,
                    )
                    .unwrap();
                    let ann_key = control::put_image(&dir, "observe", jpg).unwrap();
                    assert!(ann_key.starts_with("gestu-frame:"));

                    let mut ann_frame = Frame::new(
                        "desktop".into(),
                        base.stamp.clone(),
                        base.source,
                        base.image,
                    );
                    ann_frame.inherit(&base);
                    ann_frame.set_marks(som.marks);
                    ann_frame.publish(&mut out);

                    // Frame::latest returns the annotated frame with marks attached.
                    let resolved = Frame::latest("desktop", "sig-som").unwrap();
                    assert_eq!(resolved.id, out["frame_id"].as_str().unwrap());
                    let m1 = resolved.resolve_mark(1).expect("mark 1 present on Frame");
                    assert_eq!(m1.name, "Save");
                    assert_eq!(m1.center, [170, 136]);

                    // Frame::pixels() and Frame::extract() MUST remain strictly unannotated!
                    let kept = resolved.pixels().expect("unannotated raw pixels preserved");
                    assert_eq!(kept.as_raw(), raw_expected.as_raw());
                    let crop = resolved.extract([100.0, 80.0, 140.0, 80.0]).unwrap();
                    assert_eq!(
                        crop.get_pixel(0, 0).0,
                        raw_expected.get_pixel(100, 80).0
                    );

                    // The stored inline JPEG decodes cleanly and reflects the drawn pill.
                    let stored_bytes = session.read(&ann_key).unwrap();
                    let decoded = image::load_from_memory(&stored_bytes).unwrap().to_rgb8();
                    assert_eq!(decoded.dimensions(), (640, 480));
                    assert_ne!(decoded.as_raw(), raw_expected.as_raw());

                    json!({})
                })
                .await;
            })
            .await;
    }

    #[test]
    fn compact_mark_serialization_omits_empty_defaults_and_shrinks_40_mark_payload() {
        let mut verbose_marks = Vec::with_capacity(40);
        let mut compact_marks = Vec::with_capacity(40);
        let mut targets = Vec::with_capacity(40);

        for i in 1..=40u32 {
            let ct = match i % 4 {
                0 => "Button",
                1 => "TabItem",
                2 => "Edit",
                _ => "ListItem",
            };
            let rect = [20 + ((i as i32 - 1) % 5) * 180, 40 + ((i as i32 - 1) / 5) * 36, 150, 28];
            let center = [rect[0] + rect[2] / 2, rect[1] + rect[3] / 2];
            let auto_id = if i % 5 == 0 {
                format!("id_{i}")
            } else {
                String::new()
            };
            let value = (i == 2).then_some("search query");
            let hint = (i == 4).then_some("Ctrl+S");
            let enabled = i != 9;
            let focused = i == 2;
            let offscreen = i == 17;
            let patterns = if i % 4 == 3 {
                Vec::new()
            } else {
                vec!["Invoke".into()]
            };

            let target = MarkTarget {
                id: i,
                rect,
                center,
                hwnd: 0,
                name: format!("Action {i}"),
                automation_id: auto_id.clone(),
                control_type: ct.into(),
                patterns: patterns.clone(),
                offscreen,
            };

            verbose_marks.push(json!({
                "id": target.id,
                "type": target.control_type,
                "name": target.name,
                "automation_id": target.automation_id,
                "value": value.unwrap_or(""),
                "hint": hint.unwrap_or(""),
                "patterns": target.patterns,
                "enabled": enabled,
                "focused": focused,
                "offscreen": target.offscreen,
                "rect": target.rect,
                "center": target.center,
            }));

            compact_marks.push(serialize_mark_compact(&target, value, hint, enabled, focused));
            targets.push(target);
        }

        // Verify defaults omitted & non-empty fields preserved.
        let m1 = &compact_marks[0];
        assert_eq!(m1["id"], 1);
        assert_eq!(m1["type"], "TabItem");
        assert_eq!(m1["name"], "Action 1");
        assert!(m1["rect"].is_array() && m1["center"].is_array());
        assert!(m1.get("automation_id").is_none());
        assert!(m1.get("value").is_none());
        assert!(m1.get("hint").is_none());
        assert!(m1.get("enabled").is_none());
        assert!(m1.get("focused").is_none());
        assert!(m1.get("offscreen").is_none());

        assert_eq!(compact_marks[1]["value"], "search query");
        assert_eq!(compact_marks[1]["focused"], true);
        assert_eq!(compact_marks[3]["hint"], "Ctrl+S");
        assert_eq!(compact_marks[4]["automation_id"], "id_5");
        assert_eq!(compact_marks[8]["enabled"], false);
        assert_eq!(compact_marks[16]["offscreen"], true);
        assert!(compact_marks[2].get("patterns").is_none());

        // MarkTarget serde skip_serializing_if also strips empty defaults and round-trips cleanly.
        let serialized_targets = serde_json::to_string(&targets).unwrap();
        assert!(!serialized_targets.contains("\"automation_id\":\"\""));
        assert!(!serialized_targets.contains("\"offscreen\":false"));
        let decoded: Vec<MarkTarget> = serde_json::from_str(&serialized_targets).unwrap();
        assert_eq!(decoded, targets);

        let verbose_payload = json!({ "success": true, "mark_count": 40, "marks": verbose_marks });
        let compact_payload = json!({ "success": true, "mark_count": 40, "marks": compact_marks });
        let verbose_bytes = verbose_payload.to_string().len();
        let compact_bytes = compact_payload.to_string().len();
        let reduction_pct = (1.0 - (compact_bytes as f64 / verbose_bytes as f64)) * 100.0;
        let raw_refs: Vec<RawElement> = targets
            .iter()
            .map(|t| RawElement {
                name: t.name.clone(),
                automation_id: t.automation_id.clone(),
                control_type: t.control_type.clone(),
                rect: t.rect,
                hwnd: t.hwnd,
                patterns: t.patterns.clone(),
                enabled: true,
                offscreen: t.offscreen,
                value: None,
                selected: None,
                toggled: None,
                expanded: None,
            })
            .collect();
        let legend_items: Vec<(u32, &RawElement)> = raw_refs
            .iter()
            .enumerate()
            .map(|(i, el)| ((i + 1) as u32, el))
            .collect();
        let legend_payload = json!({
            "success": true,
            "mark_count": 40,
            "marks_legend": format_marks_legend(&legend_items),
        });
        let legend_bytes = legend_payload.to_string().len();
        println!(
            "40-mark observe payload: verbose={verbose_bytes} B -> compact_marks={compact_bytes} B ({reduction_pct:.1}% reduction), marks_legend={legend_bytes} B ({:.1}% reduction)",
            (1.0 - (legend_bytes as f64 / verbose_bytes as f64)) * 100.0
        );
        assert!(
            reduction_pct >= 40.0,
            "expected >=40% reduction on 40-mark payload, got {reduction_pct:.1}% ({verbose_bytes} -> {compact_bytes})"
        );
        assert!(
            legend_bytes < verbose_bytes / 4,
            "marks_legend should be >75% smaller than verbose mark JSON"
        );
    }
}
