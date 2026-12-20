//! A vector illustration the model drew itself, made safe to render (port of Android's
//! `SvgArtSanitizer`).
//!
//! The model writes an SVG — in a ```gestu-art fence, or in a gestu-ui `image` node's `svg`
//! field — and the app draws it natively. The allowlist is drawing only: shapes, text, groups,
//! gradients, clips, masks, patterns, markers and filter primitives. Anything that can reach
//! outside the drawing or run code is removed: `script`, `foreignObject`, `image`, animation,
//! `a` (its children are kept), event handlers, any `href` that is not an in-document `#id`, and
//! any `url(…)` or `@import` pointing outside the document. The result is always well-formed XML,
//! because the SVG parser is strict and a stray `&` would otherwise blank the picture.

use crate::turn_runtime::lock_recover;
use std::collections::HashSet;

/// A sanitised drawing.
#[derive(Debug, Clone, PartialEq)]
pub struct SvgArt {
    /// A single well-formed `<svg>` root with the SVG namespace declared.
    pub svg: String,
    /// The drawing's `<title>`, used as its caption.
    pub title: Option<String>,
    /// Width over height, clamped to what a chat column can show.
    pub aspect_ratio: f32,
    /// True when anything was stripped or repaired.
    pub removed: bool,
}

pub const MAX_SOURCE_CHARS: usize = 120_000;
pub const MAX_ELEMENTS: usize = 5_000;
const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
const DEFAULT_RATIO: f32 = 4.0 / 3.0;
const MIN_RATIO: f32 = 0.4;
const MAX_RATIO: f32 = 3.2;
const MAX_TITLE_CHARS: usize = 80;

const ELEMENTS: &[&str] = &[
    "svg",
    "g",
    "defs",
    "title",
    "desc",
    "symbol",
    "use",
    "marker",
    "style",
    "path",
    "rect",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "text",
    "tspan",
    "textPath",
    "linearGradient",
    "radialGradient",
    "stop",
    "pattern",
    "clipPath",
    "mask",
    "filter",
    "feGaussianBlur",
    "feOffset",
    "feBlend",
    "feColorMatrix",
    "feComponentTransfer",
    "feFuncR",
    "feFuncG",
    "feFuncB",
    "feFuncA",
    "feComposite",
    "feFlood",
    "feMerge",
    "feMergeNode",
    "feDropShadow",
    "feTurbulence",
    "feDisplacementMap",
    "feMorphology",
    "feSpecularLighting",
    "feDiffuseLighting",
    "fePointLight",
    "feDistantLight",
    "feSpotLight",
    "feTile",
];

const DROPPED_WITH_CONTENT: &[&str] = &[
    "script",
    "foreignobject",
    "image",
    "iframe",
    "object",
    "embed",
    "audio",
    "video",
    "animate",
    "animatemotion",
    "animatetransform",
    "animatecolor",
    "set",
    "mpath",
    "feimage",
    "handler",
    "listener",
    "metadata",
];

const UNWRAPPED: &[&str] = &["a", "switch"];

fn canonical_element(lower: &str) -> Option<&'static str> {
    ELEMENTS
        .iter()
        .copied()
        .find(|e| e.eq_ignore_ascii_case(lower))
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-')
}

/// Index of the `>` closing a tag that starts its attributes at `from`, honouring quotes; `None`
/// when a `<` or the end arrives first.
fn find_tag_end(s: &[char], from: usize) -> Option<usize> {
    let mut quote: Option<char> = None;
    let mut i = from;
    while i < s.len() {
        let c = s[i];
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                '"' | '\'' => quote = Some(c),
                '>' => return Some(i),
                '<' => return None,
                _ => {}
            },
        }
        i += 1;
    }
    None
}

fn find_str(hay: &[char], needle: &str, from: usize) -> Option<usize> {
    let n: Vec<char> = needle.chars().collect();
    if n.is_empty() || hay.len() < n.len() {
        return None;
    }
    (from..=hay.len() - n.len()).find(|&i| hay[i..i + n.len()] == n[..])
}

fn starts_with_at(hay: &[char], i: usize, needle: &str) -> bool {
    let n: Vec<char> = needle.chars().collect();
    hay.len() >= i + n.len() && hay[i..i + n.len()] == n[..]
}

fn decode_entities(v: &str) -> String {
    v.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// `&` not already starting an entity becomes `&amp;`.
fn escape_ampersands(v: &str) -> String {
    let chars: Vec<char> = v.chars().collect();
    let mut out = String::with_capacity(v.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '&' {
            // Entity: &name; &#123; &#x1F;
            let mut j = i + 1;
            let hex = j < chars.len() && chars[j] == '#';
            if hex {
                j += 1;
                if j < chars.len() && (chars[j] == 'x' || chars[j] == 'X') {
                    j += 1;
                }
            }
            let body_start = j;
            while j < chars.len() && chars[j].is_ascii_alphanumeric() {
                j += 1;
            }
            if j > body_start && j < chars.len() && chars[j] == ';' {
                out.extend(&chars[i..=j]);
                i = j + 1;
                continue;
            }
            out.push_str("&amp;");
        } else {
            out.push(chars[i]);
        }
        i += 1;
    }
    out
}

fn escape_text(v: &str) -> String {
    escape_ampersands(v)
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_attribute(v: &str) -> String {
    escape_ampersands(v)
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// True when the value holds a `url(...)` that is not an in-document `#id`.
fn has_external_url(v: &str) -> bool {
    let lower = v.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find("url(") {
        let rest = lower[from + pos + 4..]
            .trim_start()
            .trim_start_matches(['\'', '"'])
            .trim_start();
        if !rest.starts_with('#') {
            return true;
        }
        from += pos + 4;
    }
    false
}

/// Removes `@import` rules and external `url(...)` references from CSS.
fn clean_css(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let lower = css.to_ascii_lowercase();
    let mut i = 0;
    while i < css.len() {
        if lower[i..].starts_with("@import") {
            let end = lower[i..].find(';').map(|e| i + e + 1).unwrap_or(css.len());
            i = end;
            continue;
        }
        if lower[i..].starts_with("url(") {
            let end = lower[i..].find(')').map(|e| i + e + 1).unwrap_or(css.len());
            let inner = &css[i..end];
            if has_external_url(inner) {
                out.push_str("none");
            } else {
                out.push_str(inner);
            }
            i = end;
            continue;
        }
        let ch = css[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out.replace("expression(", "")
}

/// Parses attributes, dropping anything unsafe. Calls `on_removed` for each drop.
fn clean_attributes(text: &str, removed: &mut bool) -> Vec<(String, String)> {
    let chars: Vec<char> = text.chars().collect();
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len()
            && !(chars[i].is_ascii_alphabetic() || chars[i] == '_' || chars[i] == ':')
        {
            i += 1;
        }
        let start = i;
        while i < chars.len()
            && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '-' | '_' | ':' | '.'))
        {
            i += 1;
        }
        if i == start {
            break;
        }
        let name: String = chars[start..i].iter().collect();
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < chars.len() && chars[i] == '=' {
            i += 1;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            if i < chars.len() && (chars[i] == '"' || chars[i] == '\'') {
                let q = chars[i];
                i += 1;
                let vs = i;
                while i < chars.len() && chars[i] != q {
                    i += 1;
                }
                value = chars[vs..i.min(chars.len())].iter().collect();
                i += 1;
            } else {
                let vs = i;
                while i < chars.len()
                    && !chars[i].is_whitespace()
                    && !matches!(chars[i], '"' | '\'' | '=' | '<' | '>' | '`')
                {
                    i += 1;
                }
                value = chars[vs..i].iter().collect();
            }
        }
        let lower = name.to_ascii_lowercase();
        if !seen.insert(lower.clone()) {
            continue;
        }
        if lower.starts_with("on") {
            *removed = true;
            continue;
        }
        if lower == "href" || lower.ends_with(":href") {
            if !value.trim().starts_with('#') {
                *removed = true;
                continue;
            }
            let key = if lower == "href" {
                "href"
            } else {
                "xlink:href"
            };
            result.push((key.to_string(), value.trim().to_string()));
            continue;
        }
        let decoded = decode_entities(&value);
        let dl = decoded.to_ascii_lowercase();
        if dl.contains("javascript:") || dl.contains("data:") {
            *removed = true;
            continue;
        }
        if lower == "style" {
            result.push((name, clean_css(&decoded)));
            continue;
        }
        if has_external_url(&decoded) {
            *removed = true;
            continue;
        }
        result.push((name, decoded));
    }
    result
}

fn first_number(s: &str) -> Option<f32> {
    let mut buf = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() || c == '.' || (c == '-' && buf.is_empty()) {
            buf.push(c);
        } else if !buf.is_empty() {
            break;
        }
    }
    buf.parse().ok()
}

fn ratio_of(view_box: Option<&str>, width: Option<&str>, height: Option<&str>) -> f32 {
    let from_vb = view_box.and_then(|vb| {
        let parts: Vec<f32> = vb
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|p| !p.is_empty())
            .filter_map(|p| p.parse().ok())
            .collect();
        (parts.len() == 4 && parts[2] > 0.0 && parts[3] > 0.0).then(|| parts[2] / parts[3])
    });
    let from_size = match (width.and_then(first_number), height.and_then(first_number)) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some(w / h),
        _ => None,
    };
    from_vb
        .or(from_size)
        .unwrap_or(DEFAULT_RATIO)
        .clamp(MIN_RATIO, MAX_RATIO)
}

fn fmt_num(v: f32) -> String {
    if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// Sanitises the body a model wrote. `None` when there is no `<svg>` to draw, or the drawing is
/// too large to be a reasonable illustration.
pub fn sanitize(source: &str) -> Option<SvgArt> {
    let mut text = source.replace("\r\n", "\n").trim().to_string();
    if text.starts_with("```") {
        text = text
            .split_once('\n')
            .map(|(_, r)| r.to_string())
            .unwrap_or_default();
        let t = text.trim_end();
        if let Some(stripped) = t.strip_suffix("```") {
            text = stripped.to_string();
        }
    }
    if text.chars().count() > MAX_SOURCE_CHARS {
        return None;
    }
    let start = text.to_ascii_lowercase().find("<svg")?;
    let s: Vec<char> = text[start..].chars().collect();
    let n = s.len();

    let mut out = String::with_capacity(n);
    let mut open: Vec<&'static str> = Vec::new();
    let mut removed = false;
    let mut title: Option<String> = None;
    let mut elements = 0usize;
    let mut drop_depth = 0usize;
    let mut drop_name: Option<String> = None;
    let mut root_seen = false;
    let mut root_closed = false;
    let (mut view_box, mut width, mut height) = (None::<String>, None::<String>, None::<String>);
    let mut uses_xlink = false;
    let mut root_index = 0usize;

    let mut i = 0usize;
    while i < n && !root_closed {
        let lt = (i..n).find(|&k| s[k] == '<');
        let chunk_end = lt.unwrap_or(n);
        if chunk_end > i && drop_depth == 0 && !open.is_empty() {
            let chunk: String = s[i..chunk_end].iter().collect();
            if open.last() == Some(&"style") {
                out.push_str(&escape_text(&clean_css(&chunk)));
            } else {
                out.push_str(&escape_text(&chunk));
            }
        }
        let Some(lt) = lt else { break };
        i = lt;
        if starts_with_at(&s, i, "<!--") {
            i = find_str(&s, "-->", i + 4).map(|e| e + 3).unwrap_or(n);
            continue;
        }
        if starts_with_at(&s, i, "<![CDATA[") {
            let end = find_str(&s, "]]>", i + 9);
            let body: String = s[i + 9..end.unwrap_or(n)].iter().collect();
            if drop_depth == 0 && !open.is_empty() {
                if open.last() == Some(&"style") {
                    out.push_str(&escape_text(&clean_css(&body)));
                } else {
                    out.push_str(&escape_text(&body));
                }
            }
            i = end.map(|e| e + 3).unwrap_or(n);
            continue;
        }
        if starts_with_at(&s, i, "<!") || starts_with_at(&s, i, "<?") {
            i = (i..n).find(|&k| s[k] == '>').map(|e| e + 1).unwrap_or(n);
            continue;
        }

        let closing = starts_with_at(&s, i, "</");
        let name_start = if closing { i + 2 } else { i + 1 };
        if name_start >= n || !is_name_start(s[name_start]) {
            if drop_depth == 0 && !open.is_empty() {
                out.push_str("&lt;");
            }
            i += 1;
            continue;
        }
        let mut name_end = name_start;
        while name_end < n && name_end - name_start < 64 && is_name_char(s[name_end]) {
            name_end += 1;
        }
        let raw_name: String = s[name_start..name_end].iter().collect();
        let lower_full = raw_name.to_ascii_lowercase();
        let lower = lower_full
            .strip_prefix("svg:")
            .unwrap_or(&lower_full)
            .to_string();
        let tag_end = find_tag_end(&s, name_end);
        if tag_end.is_none() {
            removed = true;
        }
        let self_closing = tag_end.is_some_and(|e| e > 0 && s[e - 1] == '/');
        let attr_text: String = match (closing, tag_end) {
            (false, Some(e)) => {
                let a: String = s[name_end..e].iter().collect();
                a.strip_suffix('/').map(str::to_string).unwrap_or(a)
            }
            _ => String::new(),
        };
        i = tag_end.map(|e| e + 1).unwrap_or(n);

        if closing {
            if drop_depth > 0 {
                if drop_name.as_deref() == Some(lower.as_str()) {
                    drop_depth -= 1;
                    if drop_depth == 0 {
                        drop_name = None;
                    }
                }
                continue;
            }
            let Some(canonical) = canonical_element(&lower) else {
                continue;
            };
            if !open.contains(&canonical) {
                removed = true;
                continue;
            }
            while let Some(top) = open.pop() {
                out.push_str("</");
                out.push_str(top);
                out.push('>');
                if top == canonical {
                    break;
                }
                removed = true;
            }
            if open.is_empty() {
                root_closed = true;
            }
            continue;
        }

        if drop_depth > 0 {
            if drop_name.as_deref() == Some(lower.as_str()) && !self_closing {
                drop_depth += 1;
            }
            continue;
        }
        if DROPPED_WITH_CONTENT.contains(&lower.as_str()) {
            removed = true;
            if !self_closing {
                drop_name = Some(lower);
                drop_depth = 1;
            }
            continue;
        }
        if UNWRAPPED.contains(&lower.as_str()) {
            removed = true;
            continue;
        }
        let Some(canonical) = canonical_element(&lower) else {
            removed = true;
            if !self_closing {
                drop_name = Some(lower);
                drop_depth = 1;
            }
            continue;
        };
        if !root_seen && canonical != "svg" {
            removed = true;
            continue;
        }
        if root_seen && open.is_empty() {
            break;
        }
        elements += 1;
        if elements > MAX_ELEMENTS {
            return None;
        }

        let attrs = clean_attributes(&attr_text, &mut removed);
        if attrs.iter().any(|(k, _)| k.starts_with("xlink:")) {
            uses_xlink = true;
        }
        if !root_seen {
            root_seen = true;
            view_box = attrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("viewBox"))
                .map(|(_, v)| v.clone());
            width = attrs
                .iter()
                .find(|(k, _)| k == "width")
                .map(|(_, v)| v.clone());
            height = attrs
                .iter()
                .find(|(k, _)| k == "height")
                .map(|(_, v)| v.clone());
            root_index = out.len();
        }
        if canonical == "title" && !self_closing && title.is_none() {
            let close = find_str(&s, "</title", i).or_else(|| find_str(&s, "</svg:title", i));
            let raw: String = s[i..close.unwrap_or(n)].iter().collect();
            let mut plain = String::new();
            let mut in_tag = false;
            for c in raw.chars() {
                match c {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    _ if !in_tag => plain.push(c),
                    _ => {}
                }
            }
            let t: String = decode_entities(&plain)
                .trim()
                .chars()
                .take(MAX_TITLE_CHARS)
                .collect();
            if !t.is_empty() {
                title = Some(t);
            }
        }

        out.push('<');
        out.push_str(canonical);
        for (k, v) in &attrs {
            if canonical == "svg" && open.is_empty() && (k == "xmlns" || k == "xmlns:xlink") {
                continue;
            }
            out.push(' ');
            out.push_str(k);
            out.push_str("=\"");
            out.push_str(&escape_attribute(v));
            out.push('"');
        }
        if self_closing {
            out.push_str("/>");
            if open.is_empty() {
                root_closed = true;
            }
        } else {
            out.push('>');
            open.push(canonical);
        }
    }

    if !root_seen {
        return None;
    }
    if !open.is_empty() {
        removed = true;
        while let Some(top) = open.pop() {
            out.push_str("</");
            out.push_str(top);
            out.push('>');
        }
    }

    let mut ns = format!(" xmlns=\"{SVG_NS}\"");
    if uses_xlink {
        ns.push_str(&format!(" xmlns:xlink=\"{XLINK_NS}\""));
    }
    if view_box.is_none()
        && let (Some(w), Some(h)) = (
            width.as_deref().and_then(first_number),
            height.as_deref().and_then(first_number),
        )
        && w > 0.0
        && h > 0.0
    {
        ns.push_str(&format!(" viewBox=\"0 0 {} {}\"", fmt_num(w), fmt_num(h)));
    }
    out.insert_str(root_index + "<svg".len(), &ns);

    Some(SvgArt {
        aspect_ratio: ratio_of(view_box.as_deref(), width.as_deref(), height.as_deref()),
        svg: out,
        title,
        removed,
    })
}

/// The sanitised drawing as an image, cached by its source.
pub fn art_image(art: &SvgArt) -> std::sync::Arc<gpui_kit::Image> {
    use std::collections::HashMap;
    use std::hash::{Hash, Hasher};
    use std::sync::{Arc, Mutex};
    static CACHE: Mutex<Option<HashMap<u64, Arc<gpui_kit::Image>>>> = Mutex::new(None);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    art.svg.hash(&mut h);
    let key = h.finish();
    let mut guard = lock_recover(&CACHE);
    let map = guard.get_or_insert_with(HashMap::new);
    if map.len() > 64 {
        map.clear();
    }
    map.entry(key)
        .or_insert_with(|| {
            // Rasterise at a generous size: the renderer scales the viewBox to these pixels.
            let svg = with_raster_size(&art.svg, art.aspect_ratio);
            Arc::new(gpui_kit::Image::from_bytes(
                gpui_kit::ImageFormat::Svg,
                svg.into_bytes(),
            ))
        })
        .clone()
}

/// Gives the root an explicit raster size (1200 px wide) so the drawing stays crisp when shown
/// across a wide chat column; the viewBox keeps its proportions.
fn with_raster_size(svg: &str, ratio: f32) -> String {
    let w = 1200.0;
    let h = (w / ratio).round();
    let mut s = svg.to_string();
    // Drop any width/height on the root, then add ours.
    if let Some(end) = s.find('>') {
        let mut root = s[..end].to_string();
        for attr in ["width", "height"] {
            if let Some(p) = root.find(&format!(" {attr}=\"")) {
                let after = p + attr.len() + 3;
                if let Some(q) = root[after..].find('"') {
                    root.replace_range(p..after + q + 1, "");
                }
            }
        }
        let self_close = root.ends_with('/');
        if self_close {
            root.pop();
        }
        root.push_str(&format!(" width=\"{w}\" height=\"{h}\""));
        if self_close {
            root.push('/');
        }
        s.replace_range(..end, &root);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_a_clean_drawing_and_reads_title_and_ratio() {
        let art = sanitize(r##"<svg viewBox="0 0 400 200"><title>Dawn</title><rect width="400" height="200" fill="#123"/></svg>"##).unwrap();
        assert_eq!(art.title.as_deref(), Some("Dawn"));
        assert!((art.aspect_ratio - 2.0).abs() < 1e-3);
        assert!(art.svg.contains("xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(!art.removed);
    }

    #[test]
    fn strips_scripts_handlers_and_external_links() {
        let art = sanitize(r##"<svg viewBox="0 0 10 10"><script>alert(1)</script><rect onclick="x()" width="1" height="1" fill="url(http://evil/x)"/><a href="http://x"><circle r="2"/></a><use href="#c"/><image href="http://x/y.png"/></svg>"##).unwrap();
        assert!(art.removed);
        assert!(!art.svg.contains("script"));
        assert!(!art.svg.contains("onclick"));
        assert!(!art.svg.contains("evil"));
        assert!(!art.svg.contains("<image"));
        assert!(art.svg.contains("<circle"), "a link's drawing is kept");
        assert!(art.svg.contains(r##"href="#c""##));
    }

    #[test]
    fn repairs_unclosed_tags_and_bare_ampersands() {
        let art = sanitize("<svg viewBox='0 0 10 10'><g><text>Salt & pepper</text>").unwrap();
        assert!(art.svg.ends_with("</g></svg>"));
        assert!(art.svg.contains("Salt &amp; pepper"));
        assert!(art.removed);
    }

    #[test]
    fn unwraps_a_fenced_body_and_refuses_non_svg() {
        assert!(sanitize("```svg\n<svg viewBox='0 0 1 1'></svg>\n```").is_some());
        assert!(sanitize("just words").is_none());
    }

    #[test]
    fn raster_size_replaces_root_dimensions() {
        let out = with_raster_size(
            r#"<svg xmlns="x" width="10" height="5" viewBox="0 0 10 5"><g/></svg>"#,
            2.0,
        );
        assert!(
            out.starts_with(r#"<svg xmlns="x" viewBox="0 0 10 5" width="1200" height="600">"#),
            "{out}"
        );
    }
}
