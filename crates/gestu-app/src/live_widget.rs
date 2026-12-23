//! Live widgets: a model-written single-file HTML mini-app (a ```gestu-widget fence), made safe
//! and run offline in its own WebView2 window, with `Gestu.send` wired back to the chat.
//!
//! Ported from Android's `LiveWidgetSanitizer` / `LiveWidgetRuntime`. The runtime JS, base CSS and
//! host shell are the phone's own (`assets/widget/`), so a widget behaves the same on both. The
//! containment is the same too: the widget runs in a sandboxed `srcdoc` frame under a CSP with
//! `connect-src 'none'`, the runtime replaces every network and storage API with an inert stub, and
//! the frame can reach native code only through the shell, which holds a per-window token.
//!
//! The window runs on its own thread with its own event loop. WebView2 pumps Windows messages while
//! it starts; doing that inside a gpui handler would re-enter gpui and abort the app.

use crate::turn_runtime::{lock_recover, write_recover};
use std::collections::{BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

use crate::state::{AppController, AppRoute, UiNotification};
use crate::theme::GestuPalette;

const RUNTIME_JS: &str = include_str!("../assets/widget/runtime.js");
const BASE_CSS: &str = include_str!("../assets/widget/base.css");
const SHELL_JS: &str = include_str!("../assets/widget/shell.js");

pub const MAX_SOURCE_CHARS: usize = 200_000;
const MAX_HEIGHT_PX: u32 = 4_000;
const MAX_PROMPT_CHARS: u32 = 4_000;
const BRIDGE_NAME: &str = "__gestuHost";

const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; object-src 'none'; frame-src 'none'; child-src 'none'; worker-src 'none'; base-uri 'none'; form-action 'none'; manifest-src 'none'";
const SHELL_CONTENT_SECURITY_POLICY: &str = "script-src 'unsafe-inline' 'unsafe-eval'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; object-src 'none'; worker-src 'none'; base-uri 'none'; form-action 'none'; manifest-src 'none'";

/// What the sanitiser removed, repaired or noticed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WidgetFinding {
    Truncated,
    StrippedExternal,
    Repaired,
    Network,
    Storage,
    Popup,
}

impl WidgetFinding {
    pub fn note(self) -> &'static str {
        match self {
            Self::Truncated => "The widget was too long and was cut short.",
            Self::StrippedExternal => {
                "External scripts, styles or media were removed — widgets run offline."
            }
            Self::Repaired => "Unclosed tags were repaired.",
            Self::Network => "It tried to reach the network; that is blocked.",
            Self::Storage => "It tried to use browser storage; that is blocked.",
            Self::Popup => "It tried to open windows or workers; that is blocked.",
        }
    }
}

/// A sanitised widget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedWidget {
    /// The model's own `<style>` blocks, cleaned, for `<head>`.
    pub head: String,
    /// Markup and scripts, repaired and stripped, for `<body>`.
    pub body: String,
    pub title: Option<String>,
    pub findings: BTreeSet<WidgetFinding>,
}

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr", "param",
];
const RAW_TEXT: &[&str] = &["script", "style", "textarea", "title"];
const BLOCKED: &[&str] = &[
    "iframe", "frame", "frameset", "object", "embed", "applet", "portal", "base", "noscript",
];
const WRAPPERS: &[&str] = &["html", "head", "body"];
const URL_ATTRS: &[&str] = &[
    "src",
    "href",
    "poster",
    "data",
    "srcset",
    "xlink:href",
    "background",
    "action",
    "cite",
    "longdesc",
    "codebase",
];
const DROPPED_ATTRS: &[&str] = &[
    "srcdoc",
    "formaction",
    "ping",
    "manifest",
    "http-equiv",
    "integrity",
    "crossorigin",
    "referrerpolicy",
];

fn is_local_url(v: &str) -> bool {
    let t = v
        .trim_matches(|c: char| c.is_whitespace() || c.is_control())
        .to_ascii_lowercase();
    t.is_empty() || t.starts_with("data:") || t.starts_with("blob:") || t.starts_with('#')
}

/// Decodes standard HTML character references in a single pass so attribute values are inspected
/// and re-escaped cleanly without double-escaping `&quot;` / `&#39;` / `&amp;` into `&amp;quot;`.
fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    while i < len {
        if bytes[i] == b'&' {
            let max_end = (i + 16).min(len);
            if let Some(rel_semi) = bytes[i + 1..max_end].iter().position(|&b| b == b';') {
                let semi = i + 1 + rel_semi;
                let entity = &s[i + 1..semi];
                if let Some(decoded) = decode_single_entity(entity) {
                    out.push(decoded);
                    i = semi + 1;
                    continue;
                }
            }
            out.push('&');
            i += 1;
        } else {
            let ch = s[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn decode_single_entity(entity: &str) -> Option<char> {
    if let Some(num) = entity.strip_prefix('#') {
        let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
            if hex.is_empty() || hex.len() > 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u32::from_str_radix(hex, 16).ok()?
        } else {
            if num.is_empty() || num.len() > 7 || !num.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            num.parse::<u32>().ok()?
        };
        return Some(if code == 0 {
            '\u{FFFD}'
        } else {
            char::from_u32(code).unwrap_or('\u{FFFD}')
        });
    }
    Some(match entity {
        "quot" | "QUOT" => '"',
        "apos" => '\'',
        "amp" | "AMP" => '&',
        "lt" | "LT" => '<',
        "gt" | "GT" => '>',
        "nbsp" => '\u{00A0}',
        "colon" => ':',
        "sol" => '/',
        "lpar" => '(',
        "rpar" => ')',
        "semi" => ';',
        "tab" => '\t',
        "newline" => '\n',
        "ndash" => '\u{2013}',
        "mdash" => '\u{2014}',
        "hellip" => '\u{2026}',
        "times" => '\u{00D7}',
        "divide" => '\u{00F7}',
        "minus" => '\u{2212}',
        "plusmn" => '\u{00B1}',
        "deg" => '\u{00B0}',
        "copy" => '\u{00A9}',
        "reg" => '\u{00AE}',
        "trade" => '\u{2122}',
        "euro" => '\u{20AC}',
        "pound" => '\u{00A3}',
        "yen" => '\u{00A5}',
        "cent" => '\u{00A2}',
        "rarr" => '\u{2192}',
        "larr" => '\u{2190}',
        "uarr" => '\u{2191}',
        "darr" => '\u{2193}',
        "bull" => '\u{2022}',
        "middot" => '\u{00B7}',
        "lsquo" => '\u{2018}',
        "rsquo" => '\u{2019}',
        "ldquo" => '\u{201C}',
        "rdquo" => '\u{201D}',
        _ => return None,
    })
}

/// Removes `@import` and `url(...)` pointing anywhere but `data:`, `blob:` or `#id`.
fn clean_css(css: &str, findings: &mut BTreeSet<WidgetFinding>) -> String {
    let lower = css.to_ascii_lowercase();
    let mut out = String::with_capacity(css.len());
    let mut i = 0;
    while i < css.len() {
        if lower[i..].starts_with("@import") {
            findings.insert(WidgetFinding::StrippedExternal);
            i = lower[i..].find(';').map(|e| i + e + 1).unwrap_or(css.len());
            continue;
        }
        if lower[i..].starts_with("url(") {
            let end = lower[i..].find(')').map(|e| i + e + 1).unwrap_or(css.len());
            let inner = css[i + 4..end.saturating_sub(1).max(i + 4)]
                .trim()
                .trim_matches(['\'', '"']);
            if is_local_url(inner) {
                out.push_str(&css[i..end]);
            } else {
                findings.insert(WidgetFinding::StrippedExternal);
                out.push_str("none");
            }
            i = end;
            continue;
        }
        let ch = css[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn parse_attrs(text: &str) -> Vec<(String, Option<String>)> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < len {
        while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= len {
            break;
        }
        let st = i;
        while i < len {
            let b = bytes[i];
            if b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'<' | b'>' | b'/' | b'=') {
                break;
            }
            if b < 0x80 {
                i += 1;
            } else {
                let ch = text[i..].chars().next().unwrap_or(' ');
                if ch.is_whitespace() {
                    break;
                }
                i += ch.len_utf8();
            }
        }
        if i == st {
            let ch = text[i..].chars().next().unwrap_or(' ');
            i += ch.len_utf8();
            continue;
        }
        let name = text[st..i].to_string();
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = None;
        if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let vs = i;
                while i < len && bytes[i] != q {
                    i += 1;
                }
                value = Some(decode_html_entities(&text[vs..i.min(len)]));
                if i < len {
                    i += 1;
                }
            } else {
                let vs = i;
                while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                value = Some(decode_html_entities(&text[vs..i]));
            }
        }
        out.push((name, value));
    }
    out
}

fn escape_attr(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

/// Zero-allocation ASCII case-insensitive substring search starting at byte offset `from`.
fn find_ci(hay: &str, needle: &str, from: usize) -> Option<usize> {
    let hb = hay.as_bytes().get(from..)?;
    let nb = needle.as_bytes();
    if nb.is_empty() {
        return Some(from);
    }
    if nb.len() > hb.len() {
        return None;
    }
    let first_lo = nb[0].to_ascii_lowercase();
    let first_hi = nb[0].to_ascii_uppercase();
    let limit = hb.len() - nb.len();
    let mut pos = 0usize;
    while pos <= limit {
        let b = hb[pos];
        if (b == first_lo || b == first_hi) && hb[pos..pos + nb.len()].eq_ignore_ascii_case(nb) {
            return Some(from + pos);
        }
        pos += 1;
    }
    None
}

/// Fast O(1) title peek for streaming widget cards (scans at most the first 4 KB without
/// running full HTML sanitization or JSON spec expansion on every token).
pub fn peek_title(source: &str) -> Option<String> {
    let unwrapped = strip_wrapping_fence(source);
    let prefix_end = unwrapped
        .char_indices()
        .take_while(|(idx, _)| *idx < 4096)
        .last()
        .map(|(idx, ch)| idx + ch.len_utf8())
        .unwrap_or(0);
    let head = &unwrapped[..prefix_end];

    if let Some(open) = find_ci(head, "<title", 0)
        && let Some(gt_rel) = head[open..].find('>')
    {
        let body_start = open + gt_rel + 1;
        if let Some(close) = find_ci(head, "</title", body_start) {
            let t = head[body_start..close].trim();
            if !t.is_empty() {
                return Some(t.chars().take(80).collect());
            }
        }
    }

    if crate::widget_spec::is_spec(head)
        && let Some(key_pos) = head.find("\"title\"")
        && let Some(colon_rel) = head[key_pos + 7..].find(':')
    {
        let after_colon = head[key_pos + 7 + colon_rel + 1..].trim_start();
        if let Some(rest) = after_colon.strip_prefix('"') {
            let mut val = String::new();
            let mut esc = false;
            for ch in rest.chars() {
                if esc {
                    val.push(ch);
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    let t = val.trim();
                    if !t.is_empty() {
                        return Some(t.chars().take(80).collect());
                    }
                    break;
                } else {
                    val.push(ch);
                    if val.len() >= 120 {
                        break;
                    }
                }
            }
        }
    }
    None
}

const SANITIZE_CACHE_CAP: usize = 64;

static SANITIZE_CACHE: OnceLock<Mutex<HashMap<(usize, u64), (String, Arc<SanitizedWidget>)>>> =
    OnceLock::new();

/// Cached `sanitize()` for repeated UI renders (finished chat cards, inline widgets, Studio).
/// Avoids re-sanitizing large HTML/SVG widgets 60 times a second on scroll/hover/streaming.
pub fn sanitize_cached(source: &str) -> Arc<SanitizedWidget> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hasher);
    let key = (source.len(), hasher.finish());

    let cache = SANITIZE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = lock_recover(cache);
        if let Some((cached_src, sanitized)) = guard.get(&key)
            && cached_src == source
        {
            return Arc::clone(sanitized);
        }
    }

    let result = Arc::new(sanitize(source));
    let mut guard = lock_recover(cache);
    if guard.len() >= SANITIZE_CACHE_CAP {
        guard.clear();
    }
    guard.insert(key, (source.to_string(), Arc::clone(&result)));
    result
}

/// Strips an outer ```html / ````gestu-widget / ~~~html fence the model wrapped inside its own
/// fence (supporting 3+ backticks, 3+ tildes, and `\r\n` line endings).
pub(crate) fn strip_wrapping_fence(s: &str) -> &str {
    let t = s.trim();
    let first = match t.as_bytes().first().copied() {
        Some(b'`') => b'`',
        Some(b'~') => b'~',
        _ => return t,
    };
    let fence_len = t.bytes().take_while(|&b| b == first).count();
    if fence_len < 3 {
        return t;
    }
    let after_fence = &t[fence_len..];
    let Some(nl) = after_fence.find('\n') else {
        return "";
    };
    let info = after_fence[..nl].trim();
    if first == b'`' && info.contains('`') {
        return t;
    }
    let body = &after_fence[nl + 1..];
    let trimmed_end = body.trim_end_matches([' ', '\t', '\r', '\n']);
    let last_line_start = trimmed_end.rfind('\n').map(|p| p + 1).unwrap_or(0);
    let last_line = trimmed_end[last_line_start..].trim();
    if last_line.len() >= fence_len && last_line.bytes().all(|b| b == first) {
        return trimmed_end[..last_line_start].trim_end_matches(['\r', '\n']);
    }
    body
}

fn is_js_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn is_regex_preceding_keyword(kw: &str) -> bool {
    matches!(
        kw,
        "return"
            | "case"
            | "typeof"
            | "void"
            | "delete"
            | "in"
            | "instanceof"
            | "new"
            | "of"
            | "throw"
            | "yield"
            | "await"
            | "else"
            | "do"
    )
}

fn next_escaped_pos(input: &str, backslash_pos: usize) -> usize {
    let after = backslash_pos + 1;
    if after >= input.len() {
        return input.len();
    }
    let ch_len = input[after..].chars().next().map_or(0, char::len_utf8);
    after + ch_len
}

/// Finds the real closing `</script` tag inside `<script>` content, ignoring `</script>` inside
/// single-quoted strings, double-quoted strings, template literals, comments, and regex literals.
fn find_script_close(input: &str, from: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let n = bytes.len();
    let mut i = from;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Code,
        LineComment,
        BlockComment,
        SingleQuote,
        DoubleQuote,
        TemplateText,
        Regex { in_class: bool },
    }

    let mut state = State::Code;
    let mut tmpl_braces: Vec<usize> = Vec::new();
    let mut regex_allowed = true;

    while i < n {
        let b = bytes[i];
        match state {
            State::Code => {
                if b == b'<'
                    && i + 8 <= n
                    && bytes[i..i + 8].eq_ignore_ascii_case(b"</script")
                    && bytes
                        .get(i + 8)
                        .is_none_or(|&c| c.is_ascii_whitespace() || c == b'>' || c == b'/')
                {
                    return Some(i);
                }
                if b == b'/' && i + 1 < n {
                    if bytes[i + 1] == b'/' {
                        state = State::LineComment;
                        i += 2;
                        continue;
                    }
                    if bytes[i + 1] == b'*' {
                        state = State::BlockComment;
                        i += 2;
                        continue;
                    }
                    if regex_allowed {
                        state = State::Regex { in_class: false };
                        i += 1;
                        continue;
                    }
                    regex_allowed = true;
                    i += 1;
                    continue;
                }
                match b {
                    b'\'' => {
                        state = State::SingleQuote;
                        regex_allowed = false;
                        i += 1;
                    }
                    b'"' => {
                        state = State::DoubleQuote;
                        regex_allowed = false;
                        i += 1;
                    }
                    b'`' => {
                        state = State::TemplateText;
                        regex_allowed = false;
                        i += 1;
                    }
                    b'{' => {
                        if let Some(top) = tmpl_braces.last_mut() {
                            *top += 1;
                        }
                        regex_allowed = true;
                        i += 1;
                    }
                    b'}' => {
                        if let Some(top) = tmpl_braces.last_mut() {
                            if *top == 0 {
                                tmpl_braces.pop();
                                state = State::TemplateText;
                                i += 1;
                                continue;
                            }
                            *top -= 1;
                        }
                        regex_allowed = true;
                        i += 1;
                    }
                    b'(' | b'[' | b',' | b';' | b':' | b'=' | b'!' | b'&' | b'|' | b'?'
                    | b'+' | b'-' | b'*' | b'%' | b'~' | b'^' | b'<' | b'>' => {
                        regex_allowed = true;
                        i += 1;
                    }
                    b')' | b']' => {
                        regex_allowed = false;
                        i += 1;
                    }
                    c if c.is_ascii_whitespace() => {
                        i += 1;
                    }
                    c if is_js_ident_char(c) => {
                        let st = i;
                        while i < n && is_js_ident_char(bytes[i]) {
                            i += 1;
                        }
                        regex_allowed = is_regex_preceding_keyword(&input[st..i]);
                    }
                    _ => {
                        let ch_len = input[i..].chars().next().map_or(1, char::len_utf8);
                        i += ch_len;
                    }
                }
            }
            State::LineComment => {
                if b == b'\n' || b == b'\r' {
                    state = State::Code;
                }
                i += 1;
            }
            State::BlockComment => {
                if b == b'*' && i + 1 < n && bytes[i + 1] == b'/' {
                    state = State::Code;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            State::SingleQuote => {
                if b == b'\\' {
                    i = next_escaped_pos(input, i);
                } else if b == b'\'' || b == b'\n' || b == b'\r' {
                    state = State::Code;
                    i += 1;
                } else {
                    i += 1;
                }
            }
            State::DoubleQuote => {
                if b == b'\\' {
                    i = next_escaped_pos(input, i);
                } else if b == b'"' || b == b'\n' || b == b'\r' {
                    state = State::Code;
                    i += 1;
                } else {
                    i += 1;
                }
            }
            State::TemplateText => {
                if b == b'\\' {
                    i = next_escaped_pos(input, i);
                } else if b == b'`' {
                    state = State::Code;
                    regex_allowed = false;
                    i += 1;
                } else if b == b'$' && i + 1 < n && bytes[i + 1] == b'{' {
                    tmpl_braces.push(0);
                    state = State::Code;
                    regex_allowed = true;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            State::Regex { in_class } => {
                if b == b'\\' {
                    i = next_escaped_pos(input, i);
                } else if b == b'\n' || b == b'\r' {
                    state = State::Code;
                    i += 1;
                } else if in_class {
                    if b == b']' {
                        state = State::Regex { in_class: false };
                    }
                    i += 1;
                } else if b == b'[' {
                    state = State::Regex { in_class: true };
                    i += 1;
                } else if b == b'/' {
                    state = State::Code;
                    regex_allowed = false;
                    i += 1;
                } else {
                    i += 1;
                }
            }
        }
    }
    None
}

/// Escapes any embedded `</script` inside a script body (e.g. inside JS strings or comments)
/// as `<\/script` so the browser's HTML5 parser never terminates `<script>` prematurely.
fn escape_embedded_script_close(js: &str) -> String {
    if find_ci(js, "</script", 0).is_none() {
        return js.to_string();
    }
    let mut out = String::with_capacity(js.len() + 8);
    let mut from = 0;
    while let Some(pos) = find_ci(js, "</script", from) {
        out.push_str(&js[from..pos]);
        out.push_str("<\\/");
        out.push_str(&js[pos + 2..pos + 8]);
        from = pos + 8;
    }
    out.push_str(&js[from..]);
    out
}

/// Returns true when a JS script uses static ES module `import` or `export` statements (ignoring
/// comments, strings, template literals, and dynamic `import(...)` / `import.meta`).
fn has_esm_import_or_export(js: &str) -> bool {
    let bytes = js.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    let mut prev_non_ws: Option<u8> = None;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Code,
        LineComment,
        BlockComment,
        SingleQuote,
        DoubleQuote,
        Template,
    }
    let mut state = State::Code;
    while i < n {
        let b = bytes[i];
        match state {
            State::Code => {
                if b == b'/' && i + 1 < n {
                    if bytes[i + 1] == b'/' {
                        state = State::LineComment;
                        i += 2;
                        continue;
                    }
                    if bytes[i + 1] == b'*' {
                        state = State::BlockComment;
                        i += 2;
                        continue;
                    }
                }
                match b {
                    b'\'' => {
                        state = State::SingleQuote;
                        prev_non_ws = Some(b);
                        i += 1;
                    }
                    b'"' => {
                        state = State::DoubleQuote;
                        prev_non_ws = Some(b);
                        i += 1;
                    }
                    b'`' => {
                        state = State::Template;
                        prev_non_ws = Some(b);
                        i += 1;
                    }
                    c if c.is_ascii_whitespace() => {
                        i += 1;
                    }
                    c if is_js_ident_char(c) => {
                        let st = i;
                        while i < n && is_js_ident_char(bytes[i]) {
                            i += 1;
                        }
                        let tok = &js[st..i];
                        if prev_non_ws != Some(b'.') {
                            let mut j = i;
                            while j < n && bytes[j].is_ascii_whitespace() {
                                j += 1;
                            }
                            let next = bytes.get(j).copied();
                            if tok == "export"
                                && matches!(
                                    next,
                                    Some(b'{')
                                        | Some(b'*')
                                        | Some(b'a'..=b'z')
                                        | Some(b'A'..=b'Z')
                                        | Some(b'_')
                                        | Some(b'$')
                                )
                            {
                                return true;
                            }
                            if tok == "import"
                                && matches!(
                                    next,
                                    Some(b'{')
                                        | Some(b'*')
                                        | Some(b'\'')
                                        | Some(b'"')
                                        | Some(b'a'..=b'z')
                                        | Some(b'A'..=b'Z')
                                        | Some(b'_')
                                        | Some(b'$')
                                )
                            {
                                return true;
                            }
                        }
                        prev_non_ws = Some(b'a');
                    }
                    _ => {
                        prev_non_ws = Some(b);
                        let ch_len = js[i..].chars().next().map_or(1, char::len_utf8);
                        i += ch_len;
                    }
                }
            }
            State::LineComment => {
                if b == b'\n' || b == b'\r' {
                    state = State::Code;
                }
                i += 1;
            }
            State::BlockComment => {
                if b == b'*' && i + 1 < n && bytes[i + 1] == b'/' {
                    state = State::Code;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            State::SingleQuote => {
                if b == b'\\' {
                    i = next_escaped_pos(js, i);
                } else if b == b'\'' || b == b'\n' || b == b'\r' {
                    state = State::Code;
                    i += 1;
                } else {
                    i += 1;
                }
            }
            State::DoubleQuote => {
                if b == b'\\' {
                    i = next_escaped_pos(js, i);
                } else if b == b'"' || b == b'\n' || b == b'\r' {
                    state = State::Code;
                    i += 1;
                } else {
                    i += 1;
                }
            }
            State::Template => {
                if b == b'\\' {
                    i = next_escaped_pos(js, i);
                } else if b == b'`' {
                    state = State::Code;
                    i += 1;
                } else {
                    i += 1;
                }
            }
        }
    }
    false
}

/// Emits sanitised HTML attributes onto an opening tag string.
fn append_sanitized_attrs(
    tag: &mut String,
    attrs: &[(String, Option<String>)],
    findings: &mut BTreeSet<WidgetFinding>,
) {
    for (k, v) in attrs {
        let kl = k.to_ascii_lowercase();
        if DROPPED_ATTRS.contains(&kl.as_str()) {
            continue;
        }
        if URL_ATTRS.contains(&kl.as_str()) && !v.as_deref().is_none_or(is_local_url) {
            findings.insert(WidgetFinding::StrippedExternal);
            continue;
        }
        match v {
            Some(v) => {
                let v = if kl == "style" {
                    clean_css(v, findings)
                } else {
                    v.clone()
                };
                tag.push_str(&format!(" {k}=\"{}\"", escape_attr(&v)));
            }
            None => tag.push_str(&format!(" {k}")),
        }
    }
}

/// Sanitises the body of a ```gestu-widget fence. Never fails: what cannot be made safe is
/// dropped, and the findings say why.
pub fn sanitize(source: &str) -> SanitizedWidget {
    // The JSON short form is expanded into widget HTML first; a description that cannot be
    // built shows why, rather than an empty card. Strip an outer fence first in case a model
    // nested ```json inside ```gestu-widget.
    let unwrapped = strip_wrapping_fence(source);
    if crate::widget_spec::is_spec(unwrapped) {
        let html = crate::widget_spec::expand(unwrapped)
            .unwrap_or_else(|e| crate::widget_spec::error_widget(&e));
        return sanitize_html(&html);
    }
    sanitize_html(source)
}

fn sanitize_html(source: &str) -> SanitizedWidget {
    let mut findings = BTreeSet::new();
    let mut input = strip_wrapping_fence(source).to_string();
    if input.len() > MAX_SOURCE_CHARS {
        let mut cut = MAX_SOURCE_CHARS;
        while !input.is_char_boundary(cut) {
            cut -= 1;
        }
        input.truncate(cut);
        findings.insert(WidgetFinding::Truncated);
    }

    let mut head = String::new();
    let mut body = String::new();
    let mut title = None;
    let mut open: Vec<String> = Vec::new();
    let mut blocked_depth = 0usize;
    let mut blocked_name = String::new();
    let mut scripts = String::new();

    let n = input.len();
    let mut i = 0usize;
    while i < n {
        let Some(lt) = input[i..].find('<').map(|p| p + i) else {
            if blocked_depth == 0 {
                body.push_str(&input[i..]);
            }
            break;
        };
        if blocked_depth == 0 {
            body.push_str(&input[i..lt]);
        }
        i = lt;
        if input[i..].starts_with("<!--") {
            i = input[i + 4..]
                .find("-->")
                .map(|e| i + 4 + e + 3)
                .unwrap_or(n);
            continue;
        }
        if input[i..].starts_with("<!") || input[i..].starts_with("<?") {
            i = input[i..].find('>').map(|e| i + e + 1).unwrap_or(n);
            continue;
        }
        let closing = input[i..].starts_with("</");
        let name_start = if closing { i + 2 } else { i + 1 };
        let name: String = input[name_start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == ':')
            .collect();
        if name.is_empty() || !name.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
            if blocked_depth == 0 {
                body.push_str("&lt;");
            }
            i += 1;
            continue;
        }
        let lower = name.to_ascii_lowercase();
        // The tag's end, honouring quotes — single linear scan (zero O(N^2) allocation).
        let j = name_start + name.len();
        let mut quote: Option<u8> = None;
        let bytes = input.as_bytes();
        let mut k = j;
        let mut ended = false;
        while k < n {
            let b = bytes[k];
            k += 1;
            match quote {
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None if b == b'"' || b == b'\'' => quote = Some(b),
                None if b == b'>' => {
                    ended = true;
                    break;
                }
                None => {}
            }
        }
        let attr_end = if ended { k - 1 } else { k };
        let attr_text = &input[j..attr_end];
        i = k;
        if !ended {
            findings.insert(WidgetFinding::Repaired);
        }

        if closing {
            if blocked_depth > 0 {
                if lower == blocked_name {
                    blocked_depth -= 1;
                }
                continue;
            }
            if WRAPPERS.contains(&lower.as_str()) {
                continue;
            }
            if let Some(pos) = open.iter().rposition(|o| *o == lower) {
                while open.len() > pos {
                    let top = open.pop().expect("open");
                    if top != lower {
                        findings.insert(WidgetFinding::Repaired);
                    }
                    body.push_str(&format!("</{top}>"));
                }
            } else {
                findings.insert(WidgetFinding::Repaired);
            }
            continue;
        }

        if blocked_depth > 0 {
            if lower == blocked_name && !VOID.contains(&lower.as_str()) {
                blocked_depth += 1;
            }
            continue;
        }
        if BLOCKED.contains(&lower.as_str()) {
            findings.insert(WidgetFinding::StrippedExternal);
            if !VOID.contains(&lower.as_str()) && !attr_text.trim_end().ends_with('/') {
                blocked_name = lower;
                blocked_depth = 1;
            }
            continue;
        }
        if WRAPPERS.contains(&lower.as_str()) {
            continue;
        }

        let trimmed_attr_text = attr_text.trim_end();
        let (attrs_src, self_closing) = match trimmed_attr_text.strip_suffix('/') {
            Some(before_slash) => (before_slash, true),
            None => (trimmed_attr_text, false),
        };
        let attrs = parse_attrs(attrs_src);
        let attr = |k: &str| {
            attrs
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(k))
                .and_then(|(_, v)| v.clone())
        };

        // Raw-text elements: take their body verbatim up to the matching close.
        if RAW_TEXT.contains(&lower.as_str()) {
            let (content, next) = if self_closing && lower == "textarea" {
                (String::new(), i)
            } else {
                let close_pos = if lower == "script" {
                    find_script_close(&input, i)
                } else {
                    let close = format!("</{lower}");
                    find_ci(&input, &close, i)
                };
                match close_pos {
                    Some(e) => (
                        input[i..e].to_string(),
                        input[e..].find('>').map(|g| e + g + 1).unwrap_or(n),
                    ),
                    None => {
                        findings.insert(WidgetFinding::Repaired);
                        (input[i..].to_string(), n)
                    }
                }
            };
            i = next;
            match lower.as_str() {
                "title" => {
                    let t = content.trim();
                    if !t.is_empty() && title.is_none() {
                        title = Some(t.chars().take(80).collect());
                    }
                }
                "style" => {
                    head.push_str("<style>");
                    head.push_str(&clean_css(&content, &mut findings));
                    head.push_str("</style>");
                }
                "script" => {
                    if attr("src").is_some_and(|s| !s.trim().is_empty()) {
                        findings.insert(WidgetFinding::StrippedExternal);
                        continue;
                    }
                    let raw_ty = attr("type").map(|t| t.trim().to_string());
                    let ty_lower = raw_ty.as_deref().map(|t| t.to_ascii_lowercase());
                    if matches!(
                        ty_lower.as_deref(),
                        Some("text/babel" | "text/jsx" | "text/tsx")
                    ) {
                        body.push_str(
                            "<div class=\"gestu-error\">JSX / Babel scripts (type=\"text/babel\") are not supported in offline widgets. Use plain HTML and JavaScript instead.</div>",
                        );
                        continue;
                    }
                    scripts.push_str(&content);
                    let keep_type = match (raw_ty.as_deref(), ty_lower.as_deref()) {
                        (Some(_), Some("module")) if !has_esm_import_or_export(&content) => None,
                        (Some(t), _) if !t.is_empty() => Some(t),
                        _ => None,
                    };
                    let mut script_open = String::from("<script");
                    if let Some(id_val) = attr("id") {
                        script_open.push_str(&format!(" id=\"{}\"", escape_attr(&id_val)));
                    }
                    if let Some(t) = keep_type {
                        script_open.push_str(&format!(" type=\"{}\"", escape_attr(t)));
                    }
                    script_open.push('>');
                    let safe_content = escape_embedded_script_close(&content);
                    body.push_str(&script_open);
                    body.push_str(&safe_content);
                    body.push_str("</script>");
                }
                _ => {
                    let mut open_tag = format!("<{lower}");
                    append_sanitized_attrs(&mut open_tag, &attrs, &mut findings);
                    open_tag.push('>');
                    body.push_str(&open_tag);
                    body.push_str(&content.replace('<', "&lt;"));
                    body.push_str(&format!("</{lower}>"));
                }
            }
            continue;
        }

        if lower == "meta" || lower == "link" {
            if lower == "link" {
                findings.insert(WidgetFinding::StrippedExternal);
            }
            continue;
        }

        let mut tag = format!("<{lower}");
        append_sanitized_attrs(&mut tag, &attrs, &mut findings);
        if self_closing && !VOID.contains(&lower.as_str()) {
            if attrs.last().is_some_and(|(_, v)| v.is_none()) {
                tag.push(' ');
            }
            tag.push_str("/>");
        } else {
            tag.push('>');
        }
        body.push_str(&tag);
        if !VOID.contains(&lower.as_str()) && !self_closing {
            open.push(lower);
        }
    }
    if !open.is_empty() {
        findings.insert(WidgetFinding::Repaired);
        while let Some(top) = open.pop() {
            body.push_str(&format!("</{top}>"));
        }
    }

    let s = scripts.as_str();
    let has = |pat: &str| s.contains(pat);
    if has("fetch(")
        || has("XMLHttpRequest")
        || has("WebSocket")
        || has("EventSource")
        || has("sendBeacon")
        || has("importScripts(")
    {
        findings.insert(WidgetFinding::Network);
    }
    if has("document.cookie") || has("localStorage") || has("sessionStorage") || has("indexedDB") {
        findings.insert(WidgetFinding::Storage);
    }
    if has("window.open(") || has("new Worker(") || has("new SharedWorker(") || has("serviceWorker")
    {
        findings.insert(WidgetFinding::Popup);
    }

    SanitizedWidget {
        head,
        body,
        title,
        findings,
    }
}

/// A JavaScript string literal safe inside a `<script>` element.
pub fn js_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 16);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The widget's colours, taken from the realm in force.
#[derive(Debug, Clone)]
pub struct WidgetTheme {
    pub dark: bool,
    pub surface: String,
    pub surface2: String,
    pub ink: String,
    pub ink2: String,
    pub ink3: String,
    pub line: String,
    pub gold: String,
    pub on_gold: String,
    pub frost: String,
    pub sage: String,
    pub coral: String,
    pub violet: String,
}

fn hex(argb: u32) -> String {
    format!("#{:06x}", argb & 0x00FF_FFFF)
}

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |v: u32, s: u32| ((v >> s) & 0xFF) as f32;
    let m = |s: u32| ((ch(a, s) + (ch(b, s) - ch(a, s)) * t).round() as u32) << s;
    0xFF00_0000 | m(16) | m(8) | m(0)
}

impl WidgetTheme {
    pub fn from_palette(p: &GestuPalette) -> Self {
        Self {
            dark: p.dark,
            surface: hex(p.surface_container_low),
            surface2: hex(p.surface_container_high),
            ink: hex(p.on_background),
            ink2: hex(p.on_surface_variant),
            ink3: hex(mix(p.on_surface_variant, p.surface_container_low, 0.35)),
            line: hex(p.outline_variant),
            gold: hex(p.primary),
            on_gold: hex(p.on_primary),
            frost: hex(p.secondary),
            sage: hex(p.tertiary),
            coral: hex(p.error),
            violet: hex(mix(p.secondary, 0xFF9B_7BFF, 0.6)),
        }
    }

    fn css(&self) -> String {
        format!(
            ":root{{color-scheme:{};--g-surface:{};--g-surface-2:{};--g-ink:{};--g-ink-2:{};--g-ink-3:{};--g-line:{};--g-gold:{};--g-on-gold:{};--g-frost:{};--g-sage:{};--g-coral:{};--g-violet:{};}}",
            if self.dark { "dark" } else { "light" },
            self.surface,
            self.surface2,
            self.ink,
            self.ink2,
            self.ink3,
            self.line,
            self.gold,
            self.on_gold,
            self.frost,
            self.sage,
            self.coral,
            self.violet
        )
    }

    fn json(&self) -> String {
        let s = js_string;
        format!(
            "{{\"dark\":{},\"surface\":{},\"surface2\":{},\"ink\":{},\"ink2\":{},\"ink3\":{},\"line\":{},\"gold\":{},\"onGold\":{},\"frost\":{},\"sage\":{},\"coral\":{},\"violet\":{},\"series\":[{},{},{},{},{}]}}",
            self.dark,
            s(&self.surface),
            s(&self.surface2),
            s(&self.ink),
            s(&self.ink2),
            s(&self.ink3),
            s(&self.line),
            s(&self.gold),
            s(&self.on_gold),
            s(&self.frost),
            s(&self.sage),
            s(&self.coral),
            s(&self.violet),
            s(&self.gold),
            s(&self.frost),
            s(&self.sage),
            s(&self.coral),
            s(&self.violet)
        )
    }
}

/// The widget document: CSP, theme, base styles and runtime around the sanitised widget.
pub fn document(widget: &SanitizedWidget, theme: &WidgetTheme) -> String {
    let mut d = String::with_capacity(RUNTIME_JS.len() + widget.body.len() + 4096);
    d.push_str("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">");
    d.push_str("<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">");
    d.push_str(&format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"{CONTENT_SECURITY_POLICY}\">"
    ));
    d.push_str("<style>");
    d.push_str(&theme.css());
    d.push_str(BASE_CSS);
    // The window gives the widget room the phone card does not: breathe at the edges.
    d.push_str("body{padding:16px 20px;background:var(--g-surface)}");
    d.push_str("</style><script>");
    d.push_str(&RUNTIME_JS.replace("__GESTU_THEME__", &theme.json()));
    d.push_str("</script>");
    d.push_str(&widget.head);
    // Keep auto-height invariant even if model CSS declares `body { min-height: 100vh !important }`.
    d.push_str("<style>html,body{height:auto!important;min-height:0!important}</style>");
    d.push_str("</head><body>");
    d.push_str(&widget.body);
    d.push_str("</body></html>");
    d
}

/// The page the window loads: the shell that relays the sandboxed widget's messages.
pub fn host_shell(widget_document: &str, token: &str, background: &str) -> String {
    let js = SHELL_JS
        .replace("__BRIDGE__", &js_string(BRIDGE_NAME))
        .replace("__TOKEN__", &js_string(token))
        .replace("__MAXH__", &MAX_HEIGHT_PX.to_string())
        .replace("__MAXP__", &MAX_PROMPT_CHARS.to_string())
        .replace("__WIDGET__", &js_string(widget_document));
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"{SHELL_CONTENT_SECURITY_POLICY}\"><style>html,body{{margin:0;padding:0;background:{background};height:100%;overflow:hidden}}iframe{{display:block;width:100%;height:100%;max-height:100vh;border:0;background:transparent}}</style></head><body><iframe id=\"w\" sandbox=\"allow-scripts allow-forms\" title=\"widget\"></iframe><script>{js}</script></body></html>"
    )
}

static CONTROLLER: std::sync::OnceLock<Arc<AppController>> = std::sync::OnceLock::new();

/// Registers the controller widget windows report to (`Gestu.send`). Called once at startup.
pub fn set_controller(ctrl: Arc<AppController>) {
    let _ = CONTROLLER.set(ctrl);
}

/// Opens a widget from a transcript card.
/// A widget's `Gestu.send`: brings the chat forward and sends the text as the user's next message.
pub fn send_from_widget(text: &str) {
    let Some(ctrl) = CONTROLLER.get() else { return };
    *write_recover(&ctrl.active_route) = AppRoute::Chat;
    let _ = ctrl.ui_tx.send(UiNotification::Navigate(AppRoute::Chat));
    let _ = ctrl.ui_tx.send(UiNotification::WindowActivate);
    ctrl.send_user_message(text.to_string());
    let _ = ctrl.ui_tx.send(UiNotification::Refresh);
}

pub fn open_from_card(source: &str, palette: &GestuPalette) {
    if let Some(ctrl) = CONTROLLER.get() {
        open_widget_window(ctrl, source, palette);
    }
}

/// Records an inline widget's runtime script error for the next turn's prompt and surfaces a
/// concise status banner, matching the pop-out widget window's error path.
pub fn report_runtime_error(err: &str) {
    let Some(ctrl) = CONTROLLER.get() else { return };
    if let Some(report) = format_runtime_error_report(err) {
        ctrl.record_widget_report(report);
    }
    let _ = ctrl
        .ui_tx
        .send(UiNotification::StatusMessage(format_widget_status_banner(
            err,
        )));
}

/// Formats sanitizer findings into a concise report for the next turn's
/// `## Live Widget Report For Your Last Answer` system prompt section.
pub fn format_findings_report(findings: &BTreeSet<WidgetFinding>) -> Option<String> {
    if findings.is_empty() {
        return None;
    }
    let lines: Vec<String> = findings.iter().map(|f| format!("- {}", f.note())).collect();
    Some(lines.join("\n"))
}

/// Formats a runtime JavaScript error reported by the widget shell for the next turn's prompt.
pub fn format_runtime_error_report(error: &str) -> Option<String> {
    let trimmed = error.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clipped: String = trimmed.chars().take(400).collect();
    Some(format!("- Runtime script error: {clipped}"))
}

/// Formats a concise user-facing status banner message when a live widget throws a script error.
pub fn format_widget_status_banner(error: &str) -> String {
    let first_line = error.lines().next().unwrap_or("").trim();
    let clipped: String = first_line.chars().take(160).collect();
    if clipped.is_empty() {
        "Live widget encountered a script error.".to_string()
    } else {
        format!("Widget error: {clipped}")
    }
}

/// Opens the widget in its own window. `Gestu.send` from the widget becomes the user's next message.
pub fn open_widget_window(ctrl: &Arc<AppController>, source: &str, palette: &GestuPalette) {
    let widget = sanitize(source);
    if let Some(report) = format_findings_report(&widget.findings) {
        ctrl.record_widget_report(report);
    }
    let theme = WidgetTheme::from_palette(palette);
    let title = widget
        .title
        .clone()
        .unwrap_or_else(|| "Live widget".to_string());
    let token = uuid::Uuid::new_v4().simple().to_string();
    let page = host_shell(&document(&widget, &theme), &token, &theme.surface);
    let ctrl = ctrl.clone();
    let spawned = std::thread::Builder::new()
        .name("gestu-widget".into())
        .spawn(move || {
            if let Err(e) = run_widget_window(&title, page, token, ctrl.clone()) {
                let _ = ctrl.ui_tx.send(UiNotification::StatusMessage(format!(
                    "The widget window could not open: {e}"
                )));
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "widget thread failed to start");
    }
}

fn run_widget_window(
    title: &str,
    page: String,
    token: String,
    ctrl: Arc<AppController>,
) -> Result<(), String> {
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::platform::run_return::EventLoopExtRunReturn;
    use tao::platform::windows::EventLoopBuilderExtWindows;
    use tao::window::WindowBuilder;

    let mut event_loop = EventLoopBuilder::new().with_any_thread(true).build();
    let window = WindowBuilder::new()
        .with_title(format!("{title} — Gestu"))
        .with_inner_size(tao::dpi::LogicalSize::new(720.0, 600.0))
        .with_min_inner_size(tao::dpi::LogicalSize::new(360.0, 280.0))
        .build(&event_loop)
        .map_err(|e| e.to_string())?;

    // CRITICAL MSI FIX: Store WebView2's user data folder under writable `data_dir/webview2`
    // rather than next to `Gestu.exe` (which fails with Access Denied under `C:\Program Files\Gestu\`).
    let webview_data_dir = ctrl.data_dir.join("webview2");
    if let Err(err) = std::fs::create_dir_all(&webview_data_dir) {
        tracing::warn!(
            error = %err,
            dir = %webview_data_dir.display(),
            "failed to create webview2 data directory"
        );
    }
    let mut web_ctx = wry::WebContext::new(Some(webview_data_dir));

    let init = format!(
        "window.{BRIDGE_NAME}={{post:function(t,j){{try{{window.ipc.postMessage(String(t)+'\\n'+String(j));}}catch(e){{}}}}}};"
    );
    let ipc_ctrl = ctrl.clone();
    let webview = wry::WebViewBuilder::new_with_web_context(&mut web_ctx)
        .with_html(page)
        .with_initialization_script(init)
        .with_devtools(false)
        .with_navigation_handler(|url| url.starts_with("about:") || url.starts_with("data:"))
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_ipc_handler(move |req| {
            let body = req.body();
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
                Some("p") => {
                    if let Some(text) = msg.get("v").and_then(|v| v.as_str())
                        && !text.trim().is_empty()
                    {
                        *write_recover(&ipc_ctrl.active_route) = AppRoute::Chat;
                        let _ = ipc_ctrl
                            .ui_tx
                            .send(UiNotification::Navigate(AppRoute::Chat));
                        let _ = ipc_ctrl.ui_tx.send(UiNotification::WindowActivate);
                        ipc_ctrl.send_user_message(text.to_string());
                        let _ = ipc_ctrl.ui_tx.send(UiNotification::Refresh);
                    }
                }
                Some("e") => {
                    if let Some(err) = msg.get("v").and_then(|v| v.as_str()) {
                        tracing::info!(error = err, "widget script error");
                        if let Some(report) = format_runtime_error_report(err) {
                            ipc_ctrl.record_widget_report(report);
                        }
                        let _ = ipc_ctrl.ui_tx.send(UiNotification::StatusMessage(
                            format_widget_status_banner(err),
                        ));
                    }
                }
                _ => {}
            }
        })
        .build(&window)
        .map_err(|e| e.to_string())?;

    event_loop.run_return(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let _keep = (&webview, &web_ctx);
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *control_flow = ControlFlow::Exit;
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_external_resources_and_keeps_inline_code() {
        let w = sanitize(
            r#"<html><head><title>Growth</title><link rel="stylesheet" href="https://cdn/x.css"><style>.a{background:url(https://x/y.png)}</style></head><body><script src="https://cdn/chart.js"></script><div class="a" onclick="go()">Hi</div><img src="https://x/y.png"><script>const s = Gestu.state({a:1}); if (1 < 2) {}</script></body></html>"#,
        );
        assert_eq!(w.title.as_deref(), Some("Growth"));
        assert!(w.findings.contains(&WidgetFinding::StrippedExternal));
        assert!(!w.body.contains("cdn/chart.js"));
        assert!(!w.body.contains("https://x/y.png"));
        assert!(!w.head.contains("https://"));
        assert!(w.body.contains("onclick=\"go()\""));
        assert!(w.body.contains("if (1 < 2)"), "script bodies stay verbatim");
        assert!(!w.body.contains("<html"));
    }

    #[test]
    fn repairs_unclosed_markup_and_truncated_scripts() {
        let w = sanitize("<div><span>open<script>let x = 1;");
        assert!(w.body.ends_with("</script></span></div>"), "{}", w.body);
        assert!(w.findings.contains(&WidgetFinding::Repaired));
    }

    #[test]
    fn blocks_frames_and_flags_network_attempts() {
        let w = sanitize(
            "<iframe src='https://evil'><p>inside</p></iframe><script>fetch('https://x')</script>",
        );
        assert!(!w.body.contains("iframe"));
        assert!(!w.body.contains("inside"));
        assert!(w.findings.contains(&WidgetFinding::Network));
    }

    #[test]
    fn js_string_cannot_close_the_script() {
        let s = js_string("</script><b>\"x\"\n");
        assert!(!s.contains("</script>"));
        assert!(s.starts_with('"') && s.ends_with('"'));
    }

    #[test]
    fn document_wires_csp_theme_and_runtime() {
        let w = sanitize("<title>T</title><p>hi</p>");
        let theme = WidgetTheme {
            dark: true,
            surface: "#000000".into(),
            surface2: "#111111".into(),
            ink: "#ffffff".into(),
            ink2: "#cccccc".into(),
            ink3: "#999999".into(),
            line: "#333333".into(),
            gold: "#d4a94a".into(),
            on_gold: "#000000".into(),
            frost: "#88aaff".into(),
            sage: "#88cc99".into(),
            coral: "#ff7766".into(),
            violet: "#aa88ff".into(),
        };
        let d = document(&w, &theme);
        assert!(d.contains("connect-src 'none'"));
        assert!(!d.contains("__GESTU_THEME__"));
        assert!(d.contains("--g-gold:#d4a94a"));
        let shell = host_shell(&d, "tok", "#000000");
        assert!(!shell.contains("__WIDGET__") && !shell.contains("__TOKEN__"));
        assert!(shell.contains("sandbox=\"allow-scripts allow-forms\""));
    }

    #[test]
    fn formats_widget_findings_and_runtime_errors_cleanly() {
        let clean = sanitize("<p>hello</p>");
        assert_eq!(format_findings_report(&clean.findings), None);

        let dirty = sanitize(
            "<script>fetch('https://example.com'); localStorage.setItem('a','b');</script>",
        );
        let report = format_findings_report(&dirty.findings).expect("findings report");
        assert!(report.contains("network"));
        assert!(report.contains("storage"));

        assert_eq!(format_runtime_error_report("   "), None);
        let err_report =
            format_runtime_error_report("ReferenceError: Chart is not defined").expect("err");
        assert!(err_report.contains("Runtime script error: ReferenceError: Chart is not defined"));

        assert_eq!(
            format_widget_status_banner("TypeError: foo is null\n  at line 12"),
            "Widget error: TypeError: foo is null"
        );
        assert_eq!(
            format_widget_status_banner("   "),
            "Live widget encountered a script error."
        );
    }

    #[test]
    fn sanitize_handles_large_widget_in_linear_time_and_peeks_title() {
        let mut big = String::from("<html><head><title>Large Dashboard</title></head><body>");
        for idx in 0..2_000 {
            big.push_str(&format!(
                "<div class=\"row\" data-idx=\"{idx}\"><span>Item {idx}</span></div>"
            ));
        }
        big.push_str("</body></html>");

        assert_eq!(peek_title(&big).as_deref(), Some("Large Dashboard"));
        assert_eq!(
            peek_title(r#"{"title":"Loan Simulator","inputs":[]"#).as_deref(),
            Some("Loan Simulator")
        );

        let started = std::time::Instant::now();
        let sanitized = sanitize_cached(&big);
        let elapsed = started.elapsed();
        assert_eq!(sanitized.title.as_deref(), Some("Large Dashboard"));
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "sanitize took {elapsed:?} on a 2,000-tag widget (regression to quadratic time)"
        );
        // Second call returns the cached Arc immediately.
        let cached = sanitize_cached(&big);
        assert!(Arc::ptr_eq(&sanitized, &cached));
    }

    #[test]
    fn preserves_entity_encoded_attributes_without_double_escaping_and_blocks_entity_xss() {
        // Ask button pattern emitted by widget_spec.rs and model-authored attributes.
        let html = r#"<button onclick="Gestu.send(&quot;Why does it curve?&quot;)">Ask</button><button onclick="if (a &amp;&amp; b &lt; 5) Gestu.send(&#39;ok&#39;)">Check</button>"#;
        let w = sanitize(html);
        assert!(
            w.body
                .contains(r#"onclick="Gestu.send(&quot;Why does it curve?&quot;)""#),
            "body: {}",
            w.body
        );
        assert!(!w.body.contains("&amp;quot;"), "must not double-escape &quot;");
        assert!(
            w.body
                .contains(r#"onclick="if (a &amp;&amp; b &lt; 5) Gestu.send('ok')""#),
            "body: {}",
            w.body
        );

        // Full widget_spec -> sanitize pipeline must keep ask buttons valid JS!
        let spec = r#"{"title":"T","inputs":[{"id":"a","max":10,"value":2}],"outputs":[{"formula":"a*2"}],"ask":[{"label":"Why?","prompt":"Explain \"A & B\""}]}"#;
        let sw = sanitize(spec);
        assert!(
            sw.body
                .contains(r#"onclick="Gestu.send(&quot;Explain \&quot;A &amp; B\&quot;&quot;)""#),
            "spec body: {}",
            sw.body
        );
        assert!(!sw.body.contains("&amp;quot;"));

        // Entity-obfuscated external URLs and javascript: URLs must still be stripped!
        let evil = r#"<a href="&#104;&#116;&#116;&#112;&#115;://evil.test/x">x</a><a href="javascript&colon;alert(1)">j</a><div style="background:url(&#104;ttps://evil.test/a.png)">s</div>"#;
        let ew = sanitize(evil);
        assert!(ew.findings.contains(&WidgetFinding::StrippedExternal));
        assert!(!ew.body.contains("evil.test"), "body: {}", ew.body);
        assert!(!ew.body.contains("javascript:"), "body: {}", ew.body);
    }

    #[test]
    fn preserves_self_closing_svg_elements() {
        let svg = r#"<svg viewBox="0 0 100 100"><defs><linearGradient id="g"><stop offset="0%" stop-color="gold"/><stop offset="100%" stop-color="blue"/></linearGradient></defs><rect x="0" y="0" width="100" height="100" fill="url(#g)" /><circle cx="50" cy="50" r="30"/><path d="M0 0 L10 10"/><line x1="0" y1="0" x2="10" y2="10"/></svg>"#;
        let w = sanitize(svg);
        assert!(w.body.contains(r#"<rect x="0" y="0" width="100" height="100" fill="url(#g)"/>"#), "body: {}", w.body);
        assert!(w.body.contains(r#"<circle cx="50" cy="50" r="30"/>"#), "body: {}", w.body);
        assert!(w.body.contains(r#"<path d="M0 0 L10 10"/>"#), "body: {}", w.body);
        assert!(w.body.contains(r#"<line x1="0" y1="0" x2="10" y2="10"/>"#), "body: {}", w.body);
        assert!(w.body.contains(r#"<stop offset="0%" stop-color="gold"/>"#), "body: {}", w.body);
        assert!(!w.findings.contains(&WidgetFinding::Repaired), "findings: {:?}", w.findings);
    }

    #[test]
    fn preserves_textarea_attributes_and_escapes_body() {
        let html = r#"<textarea id="notes" name="notes" data-bind="notes" rows="4" cols="40" placeholder="Type here..." oninput="update()">hello <world></textarea><p>after</p>"#;
        let w = sanitize(html);
        assert!(
            w.body.contains(
                r#"<textarea id="notes" name="notes" data-bind="notes" rows="4" cols="40" placeholder="Type here..." oninput="update()">hello &lt;world></textarea>"#
            ),
            "body: {}",
            w.body
        );
        assert!(w.body.contains("<p>after</p>"));

        // Self-closing textarea does not eat following content.
        let self_close = r#"<textarea id="t" rows="2" /><p>next</p>"#;
        let sw = sanitize(self_close);
        assert!(sw.body.contains(r#"<textarea id="t" rows="2"></textarea><p>next</p>"#), "body: {}", sw.body);
    }

    #[test]
    fn script_close_scanner_ignores_strings_comments_and_templates() {
        let html = r#"<script>
const a = "</script>";
const b = '</script>';
const c = `<div>${"</script>"}</div></script>`;
// </script>
/* </script> */
const re = /<\/script>/i;
const ok = 42;
</script><p>still here</p>"#;
        let w = sanitize(html);
        assert!(w.body.contains("const ok = 42;"), "body: {}", w.body);
        assert!(w.body.contains("<p>still here</p>"), "body: {}", w.body);
        assert_eq!(w.body.matches("</script>").count(), 1, "only one real close tag: {}", w.body);
        assert!(!w.findings.contains(&WidgetFinding::Repaired));
    }

    #[test]
    fn script_type_module_without_imports_and_babel_handling() {
        let mod_no_imports = r#"<button onclick="go()">Go</button><script type="module">function go(){ Gestu.send("hi"); }</script>"#;
        let w1 = sanitize(mod_no_imports);
        assert!(!w1.body.contains("type=\"module\""), "body: {}", w1.body);
        assert!(w1.body.contains("<script>function go()"), "body: {}", w1.body);

        let mod_with_export = r#"<script type="module">export const x = 1;</script>"#;
        let w2 = sanitize(mod_with_export);
        assert!(w2.body.contains("type=\"module\""), "body: {}", w2.body);

        let babel = r#"<div id="root"></div><script type="text/babel">const App = () => <div/>;</script>"#;
        let w3 = sanitize(babel);
        assert!(w3.body.contains("gestu-error"), "body: {}", w3.body);
        assert!(!w3.body.contains("<script"), "body: {}", w3.body);
    }

    #[test]
    fn strip_wrapping_fence_handles_four_backticks_tildes_and_crlf() {
        assert_eq!(
            strip_wrapping_fence("````html\r\n<p>```inner```</p>\r\n````"),
            "<p>```inner```</p>"
        );
        assert_eq!(
            strip_wrapping_fence("~~~gestu-widget\r\n<p>hi</p>\r\n~~~"),
            "<p>hi</p>"
        );
        assert_eq!(
            strip_wrapping_fence("```json\r\n{\"a\":1}\r\n```"),
            "{\"a\":1}"
        );
    }

    #[test]
    fn host_shell_and_document_guard_auto_height() {
        let w = sanitize("<style>body{min-height:100vh!important}</style><p>hi</p>");
        let theme = WidgetTheme {
            dark: true,
            surface: "#000000".into(),
            surface2: "#111111".into(),
            ink: "#ffffff".into(),
            ink2: "#cccccc".into(),
            ink3: "#999999".into(),
            line: "#333333".into(),
            gold: "#d4a94a".into(),
            on_gold: "#000000".into(),
            frost: "#88aaff".into(),
            sage: "#88cc99".into(),
            coral: "#ff7766".into(),
            violet: "#aa88ff".into(),
        };
        let d = document(&w, &theme);
        assert!(d.contains("html,body{height:auto!important;min-height:0!important}"));
        let shell = host_shell(&d, "tok", "#000000");
        assert!(!shell.contains("height:100%!important"));
        assert!(shell.contains("max-height:100vh"));
    }
}
