use crate::turn_runtime::lock_recover;
use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    AnyElement, ClipboardItem, FontStyle, FontWeight, HighlightStyle, Hsla, InteractiveElement,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement, StrikethroughStyle,
    Styled, StyledText, UnderlineStyle, div, prelude::FluentBuilder as _, px,
};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use crate::icons::{IconName, icon};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::dynamic_ui::{
    DynamicUiContext, parse_gestu_ui, parse_repaired_json_value, parse_ui_with_diagnostics,
    parse_ui_with_diagnostics_streaming, render_gestu_ui_card_with_source,
};
use crate::ui::file_paths::{
    detect_local_paths_in_text, extract_context_dirs_from_text, normalize_windows_path,
    parse_file_url, resolve_candidate_path,
};
use crate::ui::selectable_text::{
    FileContextMenuCallback, InteractiveRange, SelectableRichText, TextTarget,
};
use crate::ui::tokens::{GestuRadius, GestuSemantics, GestuSpacing};
use gpui_kit::StyledImage as _;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    strikethrough: bool,
    code: bool,
    math: bool,
    link: Option<String>,
}

impl InlineStyle {
    fn is_plain(&self) -> bool {
        !self.bold
            && !self.italic
            && !self.strikethrough
            && !self.code
            && !self.math
            && self.link.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StyledRun {
    range: Range<usize>,
    style: InlineStyle,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct RichText {
    text: String,
    runs: Vec<StyledRun>,
}

impl RichText {
    fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    fn push_str(&mut self, s: &str, style: &InlineStyle) {
        if s.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(s);
        let end = self.text.len();
        if !style.is_plain() {
            if let Some(last) = self.runs.last_mut()
                && last.range.end == start
                && last.style == *style
            {
                last.range.end = end;
            } else {
                self.runs.push(StyledRun {
                    range: start..end,
                    style: style.clone(),
                });
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListMarker {
    Bullet,
    Ordered(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ListItem {
    marker: ListMarker,
    task: Option<bool>,
    content: RichText,
    children: Vec<Block>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TableAlign {
    Left,
    Center,
    Right,
}

impl From<Alignment> for TableAlign {
    fn from(value: Alignment) -> Self {
        match value {
            Alignment::Center => Self::Center,
            Alignment::Right => Self::Right,
            Alignment::None | Alignment::Left => Self::Left,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Block {
    Heading(u8, RichText),
    Paragraph(RichText),
    Code {
        lang: String,
        code: String,
    },
    Math {
        raw: String,
        formatted: String,
    },
    List(Vec<ListItem>),
    Blockquote(Vec<Block>),
    Table {
        alignments: Vec<TableAlign>,
        headers: Vec<RichText>,
        rows: Vec<Vec<RichText>>,
    },
    Rule,
}

/// Rendering options for selectable markdown with local file-path right-click detection.
#[derive(Clone, Default)]
pub struct MarkdownRenderOptions {
    /// Candidate base directories for resolving relative or listed filenames.
    pub base_dirs: Vec<PathBuf>,
    /// Callback invoked on right-clicking a detected local file or directory path.
    pub on_file_context_menu: Option<FileContextMenuCallback>,
    /// Starting document order for window-scoped text selection across blocks/messages.
    pub doc_order_start: u64,
}

/// Recognized Gestu UI fenced code block kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiFenceKind {
    GestuUi,
    GestuWidget,
    GestuArt,
}

/// Classifies a markdown code-fence info string (`lang`) into a [`UiFenceKind`].
/// Uses the first whitespace-separated token (lowercased) and accepts common LLM aliases.
pub fn classify_ui_fence(lang: &str) -> Option<UiFenceKind> {
    let token = lang
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| matches!(c, '`' | '~' | ',' | ';'))
        .to_ascii_lowercase();
    match token.as_str() {
        "gestu-ui" | "gestu_ui" | "gestuui" | "interactive-ui" | "interactive_ui" => {
            Some(UiFenceKind::GestuUi)
        }
        "gestu-widget" | "gestu_widget" | "live-widget" | "live_widget" => {
            Some(UiFenceKind::GestuWidget)
        }
        "gestu-art" | "gestu_art" => Some(UiFenceKind::GestuArt),
        _ => None,
    }
}

fn looks_like_widget_spec_value(val: &serde_json::Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    // Widget specs never declare a Gestu-UI root `"type"`.
    if obj.contains_key("type")
        || obj.contains_key("component")
        || obj.contains_key("kind")
        || obj.contains_key("node")
    {
        return false;
    }
    let has_inputs = obj
        .get("inputs")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|arr| !arr.is_empty() && arr.iter().any(serde_json::Value::is_object));
    let has_outputs = obj
        .get("outputs")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|arr| !arr.is_empty());
    let has_chart = obj.get("chart").is_some_and(serde_json::Value::is_object);
    let has_ask = obj
        .get("ask")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|arr| !arr.is_empty());
    (has_inputs && (has_outputs || has_chart || has_ask)) || (has_outputs && has_chart)
}

fn looks_like_gestu_ui_value(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Array(arr) => {
            !arr.is_empty() && arr.iter().all(looks_like_gestu_ui_value)
        }
        serde_json::Value::Object(obj) => {
            if let Some(raw_ty) = obj
                .get("type")
                .or_else(|| obj.get("component"))
                .or_else(|| obj.get("kind"))
                .or_else(|| obj.get("node"))
                .and_then(serde_json::Value::as_str)
            {
                let ty = raw_ty.trim().to_ascii_lowercase();
                let is_layout = matches!(
                    ty.as_str(),
                    "card"
                        | "column"
                        | "row"
                        | "grid"
                        | "box"
                        | "vstack"
                        | "hstack"
                        | "rows"
                        | "columns"
                        | "stack"
                        | "container"
                        | "section"
                        | "panel"
                        | "group"
                        | "wrapper"
                        | "tabs"
                        | "accordion"
                );
                if is_layout {
                    let has_structure = ["children", "tabs", "components", "items", "title", "action"]
                        .iter()
                        .any(|k| obj.contains_key(*k));
                    if !has_structure {
                        return false;
                    }
                    if let Some(children) = obj.get("children").and_then(serde_json::Value::as_array)
                        && !children.is_empty()
                    {
                        return children.iter().any(|c| {
                            c.is_string()
                                || c.as_object().is_some_and(|co| {
                                    co.contains_key("type")
                                        || co.contains_key("component")
                                        || co.contains_key("kind")
                                        || co.contains_key("node")
                                })
                        });
                    }
                    return true;
                }
                let is_widget_node = matches!(
                    ty.as_str(),
                    "choice"
                        | "text_input"
                        | "input"
                        | "text_field"
                        | "slider"
                        | "checkbox"
                        | "switch"
                        | "toggle"
                        | "select"
                        | "radio_group"
                        | "dropdown"
                        | "chip_group"
                        | "chips"
                        | "stat"
                        | "metric"
                        | "table"
                        | "chart"
                        | "progress"
                        | "alert"
                        | "callout"
                        | "banner"
                        | "key_value"
                        | "kv"
                        | "countdown"
                        | "timer"
                        | "button"
                        | "list"
                        | "heading"
                        | "header"
                        | "badge"
                        | "tag"
                        | "pill"
                        | "quote"
                        | "blockquote"
                        | "text"
                        | "image"
                        | "illustration"
                        | "icon"
                        | "avatar"
                        | "code"
                        | "divider"
                );
                if is_widget_node {
                    if ty == "divider" {
                        return true;
                    }
                    return [
                        "options",
                        "headers",
                        "columns",
                        "rows",
                        "items",
                        "values",
                        "labels",
                        "data",
                        "chips",
                        "action",
                        "confirmLabel",
                        "confirm_label",
                        "checked",
                        "min",
                        "max",
                        "severity",
                        "message",
                        "label",
                        "value",
                        "text",
                        "title",
                        "seconds",
                        "svg",
                        "key",
                        "code",
                        "ordered",
                        "style",
                    ]
                    .iter()
                    .any(|k| obj.contains_key(*k));
                }
                return false;
            }

            // Explicit wrapper shapes without root `"type"`
            for wrapper_key in ["ui", "card", "root", "layout"] {
                if let Some(inner) = obj.get(wrapper_key)
                    && looks_like_gestu_ui_value(inner)
                {
                    return true;
                }
            }
            for list_key in ["components", "children", "elements"] {
                if let Some(arr) = obj.get(list_key).and_then(serde_json::Value::as_array)
                    && !arr.is_empty()
                    && arr.iter().any(|item| item.is_object() && looks_like_gestu_ui_value(item))
                    && arr
                        .iter()
                        .all(|item| item.is_string() || looks_like_gestu_ui_value(item))
                {
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

/// Auto-detects an unlabeled or mislabeled (`json`, `html`, or empty-lang) UI block once streaming
/// has finished so regular code blocks never flicker mid-stream.
pub fn detect_unlabeled_ui_block(
    lang: &str,
    body: &str,
    is_streaming: bool,
) -> Option<UiFenceKind> {
    if is_streaming {
        return None;
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    let token = lang
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    if token.is_empty() || matches!(token.as_str(), "json" | "jsonc" | "json5" | "ndjson") {
        if let Some(val) = parse_repaired_json_value(trimmed) {
            if looks_like_gestu_ui_value(&val) && parse_gestu_ui(trimmed).is_some() {
                return Some(UiFenceKind::GestuUi);
            }
            if looks_like_widget_spec_value(&val)
                && (crate::widget_spec::is_spec(trimmed) || !trimmed.contains("<script"))
            {
                return Some(UiFenceKind::GestuWidget);
            }
        }
        // NDJSON Gestu-UI inside ```json
        let lines: Vec<&str> = trimmed
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.len() > 1
            && lines.iter().all(|l| l.starts_with('{'))
            && lines
                .first()
                .and_then(|l| parse_repaired_json_value(l))
                .is_some_and(|v| looks_like_gestu_ui_value(&v))
            && parse_gestu_ui(trimmed).is_some()
        {
            return Some(UiFenceKind::GestuUi);
        }
        return None;
    }

    if matches!(token.as_str(), "html" | "htm" | "xhtml")
        && (body.contains("Gestu.state(")
            || body.contains("gestu.state(")
            || body.contains("Gestu.send(")
            || body.contains("gestu.send(")
            || body.contains("Gestu.ask(")
            || body.contains("gestu.ask(")
            || body.contains("data-bind="))
    {
        return Some(UiFenceKind::GestuWidget);
    }

    None
}

/// Resolves the final [`UiFenceKind`] for a code block, combining explicit fence classification,
/// unlabeled `json`/`html` auto-detection, and cross-fence recovery (`gestu-ui` <-> `gestu-widget`).
pub fn resolve_ui_fence(lang: &str, body: &str, is_streaming: bool) -> Option<UiFenceKind> {
    match classify_ui_fence(lang) {
        Some(UiFenceKind::GestuUi) => {
            if !is_streaming
                && let Some(val) = parse_repaired_json_value(body)
                && looks_like_widget_spec_value(&val)
                && !looks_like_gestu_ui_value(&val)
            {
                return Some(UiFenceKind::GestuWidget);
            }
            Some(UiFenceKind::GestuUi)
        }
        Some(UiFenceKind::GestuWidget) => {
            if !is_streaming
                && !body.contains("<script")
                && let Some(val) = parse_repaired_json_value(body)
                && looks_like_gestu_ui_value(&val)
                && !looks_like_widget_spec_value(&val)
                && parse_gestu_ui(body).is_some()
            {
                return Some(UiFenceKind::GestuUi);
            }
            Some(UiFenceKind::GestuWidget)
        }
        Some(UiFenceKind::GestuArt) => Some(UiFenceKind::GestuArt),
        None => detect_unlabeled_ui_block(lang, body, is_streaming),
    }
}

fn is_streaming_prefix(prefix: &str) -> bool {
    prefix == "streaming" || prefix.ends_with("-streaming")
}

fn failed_ui_card_header(is_streaming: bool) -> &'static str {
    if is_streaming {
        "UI Card (streaming...)"
    } else {
        "UI Card (could not parse)"
    }
}

struct RenderCtx<'a, 'b> {
    palette: &'a GestuPalette,
    prefix: &'a str,
    is_streaming: bool,
    next_id: usize,
    next_doc_order: u64,
    base_dirs: Vec<PathBuf>,
    on_file_context_menu: Option<FileContextMenuCallback>,
    ui_ctx: Option<&'a mut DynamicUiContext<'b>>,
}

impl<'a, 'b> RenderCtx<'a, 'b> {
    fn alloc_id(&mut self, kind: &str) -> SharedString {
        let id = self.next_id;
        self.next_id += 1;
        SharedString::from(format!("{}-{kind}-{id}", self.prefix))
    }

    fn alloc_doc_order(&mut self) -> u64 {
        let order = self.next_doc_order;
        self.next_doc_order = self.next_doc_order.saturating_add(1);
        order
    }
}

pub fn selection_highlight_color(palette: &GestuPalette) -> Hsla {
    argb_alpha(palette.primary, if palette.dark { 0.34 } else { 0.24 })
}

/// Renders a plain text run with full drag-to-highlight selection, `Ctrl+C` copy,
/// and right-click file-path reveal in Windows Explorer.
pub fn render_selectable_text(
    id: impl Into<SharedString>,
    text: impl Into<String>,
    palette: &GestuPalette,
    base_dirs: &[PathBuf],
    allow_bare_names: bool,
    doc_order: u64,
    on_file_context_menu: Option<FileContextMenuCallback>,
) -> AnyElement {
    let text = text.into();
    if text.is_empty() {
        return StyledText::new(text).into_any_element();
    }
    let detected = detect_local_paths_in_text(&text, &[], &[], base_dirs, allow_bare_names);
    let mut file_ranges: Vec<Range<usize>> = Vec::with_capacity(detected.len());
    let mut interactive: Vec<InteractiveRange> = Vec::with_capacity(detected.len());
    for span in detected.iter() {
        file_ranges.push(span.range.clone());
        interactive.push(InteractiveRange {
            range: span.range.clone(),
            target: TextTarget::LocalPath(span.resolved.clone()),
        });
    }
    let styled = if file_ranges.is_empty() {
        StyledText::new(text.clone())
    } else {
        let merged = merge_file_highlights(
            &[],
            &file_ranges,
            argb_to_hsla(palette.primary),
            file_underline_style(palette),
        );
        StyledText::new(text.clone()).with_highlights(merged)
    };
    SelectableRichText::new(
        id.into(),
        text,
        styled,
        doc_order,
        selection_highlight_color(palette),
    )
    .with_interactive_ranges(interactive, on_file_context_menu)
    .into_any_element()
}

#[allow(dead_code)]
pub fn render_markdown(
    markdown: &str,
    palette: &GestuPalette,
    block_prefix: &str,
) -> impl IntoElement {
    render_markdown_with_ui(markdown, palette, block_prefix, None)
}

pub fn render_markdown_with_ui<'a>(
    markdown: &str,
    palette: &GestuPalette,
    block_prefix: &str,
    ui_ctx: Option<&mut DynamicUiContext<'a>>,
) -> impl IntoElement {
    let (el, _) = render_markdown_with_options(
        markdown,
        palette,
        block_prefix,
        ui_ctx,
        &MarkdownRenderOptions::default(),
    );
    el
}

pub fn render_markdown_with_options<'a>(
    markdown: &str,
    palette: &GestuPalette,
    block_prefix: &str,
    ui_ctx: Option<&mut DynamicUiContext<'a>>,
    opts: &MarkdownRenderOptions,
) -> (gpui_kit::Div, u64) {
    // Extract directory context from the whole message once so bullet lists / tables underneath
    // a heading like "Files in C:\Users\...\Desktop:" automatically resolve bare filenames.
    // Skip re-scanning giant streaming widget/code payloads on every token frame.
    let mut base_dirs = if is_streaming_prefix(block_prefix) && markdown.len() > 8_192 {
        Vec::new()
    } else {
        cached_context_dirs_from_text(markdown)
    };
    let mut seen: HashSet<String> = base_dirs
        .iter()
        .map(|d| normalize_windows_path(d).to_ascii_lowercase())
        .collect();
    for d in &opts.base_dirs {
        let key = normalize_windows_path(d).to_ascii_lowercase();
        if !key.is_empty() && seen.insert(key) {
            base_dirs.push(d.clone());
        }
    }

    // Finished messages reuse the full-document Arc cache (zero deep clones per frame); the
    // actively streaming reply caches its immutable completed-paragraph prefix so 3,000-word
    // essays only re-parse the trailing active block on each tick.
    let streaming_now = is_streaming_prefix(block_prefix);
    let mut ctx = RenderCtx {
        palette,
        prefix: block_prefix,
        is_streaming: streaming_now,
        next_id: 0,
        next_doc_order: opts.doc_order_start.max(1),
        base_dirs,
        on_file_context_menu: opts.on_file_context_menu.clone(),
        ui_ctx,
    };
    let rendered = if block_prefix == "streaming" {
        let (prefix_blocks, tail_blocks) = cached_streaming_blocks_split(markdown);
        render_blocks_split(&prefix_blocks, &tail_blocks, &mut ctx, 0)
    } else {
        let blocks = cached_blocks(markdown);
        render_blocks(&blocks, &mut ctx, 0)
    };
    (rendered, ctx.next_doc_order)
}

fn render_blocks_split(
    prefix: &[Block],
    tail: &[Block],
    ctx: &mut RenderCtx<'_, '_>,
    list_depth: usize,
) -> gpui_kit::Div {
    let mut container = div().w_full().min_w_0().flex().flex_col().gap(px(8.0));
    let saved_streaming = ctx.is_streaming;
    // Blocks in the stable prefix are already completed top-level blocks.
    ctx.is_streaming = false;
    for block in prefix {
        container = container.child(render_block(block, ctx, list_depth));
    }
    ctx.is_streaming = saved_streaming;
    for block in tail {
        container = container.child(render_block(block, ctx, list_depth));
    }
    container
}

fn render_blocks(
    blocks: &[Block],
    ctx: &mut RenderCtx<'_, '_>,
    list_depth: usize,
) -> gpui_kit::Div {
    let mut container = div().w_full().min_w_0().flex().flex_col().gap(px(8.0));
    for block in blocks {
        container = container.child(render_block(block, ctx, list_depth));
    }
    container
}

fn render_block(block: &Block, ctx: &mut RenderCtx<'_, '_>, list_depth: usize) -> AnyElement {
    let palette = ctx.palette;
    let line = hairline(palette);

    match block {
        Block::Heading(level, text) => {
            let level = *level;
            let (size, top_pad) = match level {
                1 => (px(20.0), px(8.0)),
                2 => (px(17.5), px(6.0)),
                3 => (px(15.5), px(4.0)),
                _ => (px(14.5), px(2.0)),
            };
            let rt_el = render_rich_text(text, ctx, false);
            div()
                .w_full()
                .min_w_0()
                .text_size(size)
                .line_height(size * 1.35)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .pt(top_pad)
                .when(level <= 2, |el| {
                    el.pb(px(4.0)).border_b_1().border_color(line)
                })
                .child(rt_el)
                .into_any_element()
        }
        Block::Paragraph(text) => {
            let rt_el = render_rich_text(text, ctx, false);
            div()
                .w_full()
                .min_w_0()
                .text_size(px(14.5))
                .line_height(px(22.0))
                .text_color(argb_to_hsla(palette.on_background))
                .child(rt_el)
                .into_any_element()
        }
        Block::Math { raw, formatted } => {
            let math_id = ctx.alloc_id("math-text");
            let math_order = ctx.alloc_doc_order();
            let copy_id = ctx.alloc_id("math-copy");
            let raw_copy = raw.clone();
            let math_el = SelectableRichText::new(
                math_id,
                formatted.clone(),
                StyledText::new(formatted.clone()),
                math_order,
                selection_highlight_color(palette),
            );
            div()
                .w_full()
                .min_w_0()
                .my(px(4.0))
                .px(px(14.0))
                .py(px(10.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container_low))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_x_scrollbar()
                        .text_center()
                        .font_family("JetBrains Mono")
                        .text_size(px(14.5))
                        .line_height(px(22.0))
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(math_el),
                )
                .child(
                    div()
                        .id(copy_id)
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(line)
                        .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                        .text_size(px(11.0))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(raw_copy.clone()));
                        })
                        .child("TeX"),
                )
                .into_any_element()
        }
        Block::Code { lang, code } => {
            let resolved_ui = resolve_ui_fence(lang, code, ctx.is_streaming);
            let mut ui_parse_error: Option<String> = None;
            let is_gestu_ui = resolved_ui == Some(UiFenceKind::GestuUi);
            if is_gestu_ui {
                let diag = if ctx.is_streaming {
                    parse_ui_with_diagnostics_streaming(code)
                } else {
                    parse_ui_with_diagnostics(code)
                };
                if let Some(ui_node) = diag.node {
                    let card_key = ctx.alloc_id("card");
                    return render_gestu_ui_card_with_source(
                        &ui_node,
                        Some(code),
                        palette,
                        card_key.as_ref(),
                        ctx.ui_ctx.as_deref_mut(),
                    );
                }
                if !ctx.is_streaming {
                    ui_parse_error = diag.error;
                }
            }

            if resolved_ui == Some(UiFenceKind::GestuArt) {
                return render_art_card(code, palette, line, ctx.is_streaming);
            }
            if resolved_ui == Some(UiFenceKind::GestuWidget) {
                let id = ctx.alloc_id("widget");
                return render_widget_card(code, palette, line, id, ctx.is_streaming);
            }

            let code_to_copy = code.clone();
            let copy_id = ctx.alloc_id("copy");
            let lang_trimmed = lang.trim();
            let header_label = if is_gestu_ui {
                failed_ui_card_header(ctx.is_streaming).to_string()
            } else if lang_trimmed.is_empty() {
                "code".to_string()
            } else {
                lang_trimmed.to_string()
            };
            let highlight_lang = if is_gestu_ui { "json" } else { lang_trimmed };
            let code_el = render_highlighted_code(code, highlight_lang, ctx);
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .rounded(px(12.0))
                .border_1()
                .border_color(if ui_parse_error.is_some() {
                    argb_alpha(palette.error, 0.45)
                } else {
                    line
                })
                .bg(argb_to_hsla(palette.surface_container_low))
                .overflow_hidden()
                .my(px(2.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(12.0))
                        .py(px(6.0))
                        .border_b_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .bg(if ui_parse_error.is_some() {
                                    argb_to_hsla(palette.error_container)
                                } else {
                                    argb_alpha(
                                        palette.on_background,
                                        if palette.dark { 0.08 } else { 0.06 },
                                    )
                                })
                                .text_size(px(11.0))
                                .font_family("JetBrains Mono")
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if ui_parse_error.is_some() {
                                    argb_to_hsla(palette.on_error_container)
                                } else {
                                    argb_to_hsla(palette.on_surface_variant)
                                })
                                .child(header_label),
                        )
                        .child(
                            div()
                                .id(copy_id)
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(line)
                                .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                                .text_size(px(11.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        code_to_copy.clone(),
                                    ));
                                })
                                .child("Copy"),
                        ),
                )
                .when_some(ui_parse_error, |el, reason| {
                    el.child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .py(px(6.0))
                            .border_b_1()
                            .border_color(line)
                            .bg(argb_alpha(palette.error_container, 0.55))
                            .text_size(px(11.5))
                            .text_color(argb_to_hsla(palette.on_error_container))
                            .child(reason),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_x_scrollbar()
                        .p(px(12.0))
                        .font_family("JetBrains Mono")
                        .text_size(px(12.5))
                        .line_height(px(19.0))
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(code_el),
                )
                .into_any_element()
        }
        Block::List(items) => {
            let indent = if list_depth == 0 { px(4.0) } else { px(14.0) };
            let mut list = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .pl(indent);

            for item in items {
                let marker_el = if let Some(checked) = item.task {
                    div()
                        .flex_shrink_0()
                        .w(px(16.0))
                        .h(px(16.0))
                        .mt(px(3.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(if checked {
                            argb_to_hsla(palette.primary)
                        } else {
                            argb_alpha(palette.on_surface_variant, 0.5)
                        })
                        .when(checked, |el| el.bg(argb_to_hsla(palette.primary)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(argb_to_hsla(palette.on_primary))
                        .child(if checked { "✓" } else { "" })
                        .into_any_element()
                } else {
                    match item.marker {
                        ListMarker::Bullet => {
                            let glyph = match list_depth {
                                0 => "•",
                                1 => "◦",
                                _ => "▪",
                            };
                            div()
                                .flex_shrink_0()
                                .w(px(14.0))
                                .text_color(argb_to_hsla(palette.primary))
                                .child(glyph)
                                .into_any_element()
                        }
                        ListMarker::Ordered(num) => div()
                            .flex_shrink_0()
                            .min_w(px(22.0))
                            .font_family("JetBrains Mono")
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(argb_to_hsla(palette.primary))
                            .child(format!("{num}."))
                            .into_any_element(),
                    }
                };

                let mut body = div().flex_1().min_w_0().flex().flex_col().gap(px(5.0));
                if !item.content.is_blank() {
                    let rt_el = render_rich_text(&item.content, ctx, true);
                    body = body.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(14.5))
                            .line_height(px(22.0))
                            .text_color(argb_to_hsla(palette.on_background))
                            .child(rt_el),
                    );
                }
                if !item.children.is_empty() {
                    body = body.child(render_blocks(&item.children, ctx, list_depth + 1));
                }

                list = list.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(8.0))
                        .text_size(px(14.5))
                        .line_height(px(22.0))
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(marker_el)
                        .child(body),
                );
            }

            list.into_any_element()
        }
        Block::Blockquote(inner_blocks) => {
            let content = render_blocks(inner_blocks, ctx, list_depth);
            div()
                .w_full()
                .min_w_0()
                .pl(px(12.0))
                .pr(px(10.0))
                .py(px(6.0))
                .rounded_r(px(8.0))
                .border_l_2()
                .border_color(argb_alpha(palette.primary, 0.55))
                .bg(argb_alpha(palette.surface_container, 0.5))
                .text_size(px(14.0))
                .line_height(px(21.0))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(content)
                .into_any_element()
        }
        Block::Table {
            alignments,
            headers,
            rows,
        } => {
            let col_count = headers
                .len()
                .max(rows.iter().map(Vec::len).max().unwrap_or(0))
                .max(1);
            let mut table_col = div().w_full().min_w_0().flex().flex_col();

            if !headers.is_empty() {
                let mut hdr_row = div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .bg(argb_to_hsla(palette.surface_container))
                    .border_b_1()
                    .border_color(line);
                for col_idx in 0..col_count {
                    let align = alignments.get(col_idx).copied().unwrap_or(TableAlign::Left);
                    let cell_rt = headers.get(col_idx);
                    let mut cell = div()
                        .flex_1()
                        .min_w(px(110.0))
                        .px(px(12.0))
                        .py(px(8.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background));
                    cell = apply_table_alignment(cell, align);
                    if col_idx + 1 < col_count {
                        cell = cell.border_r_1().border_color(line);
                    }
                    if let Some(rt) = cell_rt
                        && !rt.is_blank()
                    {
                        // The text takes the cell width so long cells wrap rather than run off.
                        cell = cell.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(render_rich_text(rt, ctx, true)),
                        );
                    }
                    hdr_row = hdr_row.child(cell);
                }
                table_col = table_col.child(hdr_row);
            }

            let row_count = rows.len();
            for (row_idx, row) in rows.iter().enumerate() {
                let mut body_row = div().w_full().flex().flex_row();
                if row_idx % 2 == 1 {
                    body_row = body_row.bg(argb_alpha(
                        palette.on_background,
                        if palette.dark { 0.025 } else { 0.03 },
                    ));
                }
                if row_idx + 1 < row_count {
                    body_row = body_row.border_b_1().border_color(line);
                }
                for col_idx in 0..col_count {
                    let align = alignments.get(col_idx).copied().unwrap_or(TableAlign::Left);
                    let cell_rt = row.get(col_idx);
                    let mut cell = div()
                        .flex_1()
                        .min_w(px(110.0))
                        .px(px(12.0))
                        .py(px(7.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .text_size(px(13.5))
                        .line_height(px(20.0))
                        .text_color(argb_to_hsla(palette.on_background));
                    cell = apply_table_alignment(cell, align);
                    if col_idx + 1 < col_count {
                        cell = cell.border_r_1().border_color(line);
                    }
                    if let Some(rt) = cell_rt
                        && !rt.is_blank()
                    {
                        // The text takes the cell width so long cells wrap rather than run off.
                        cell = cell.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(render_rich_text(rt, ctx, true)),
                        );
                    }
                    body_row = body_row.child(cell);
                }
                table_col = table_col.child(body_row);
            }

            div()
                .w_full()
                .min_w_0()
                .overflow_x_scrollbar()
                .my(px(4.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container_low))
                .child(table_col)
                .into_any_element()
        }
        Block::Rule => div()
            .w_full()
            .h(px(1.0))
            .my(px(6.0))
            .bg(line)
            .into_any_element(),
    }
}

fn apply_table_alignment(cell: gpui_kit::Div, align: TableAlign) -> gpui_kit::Div {
    match align {
        TableAlign::Left => cell.justify_start().text_left(),
        TableAlign::Center => cell.justify_center().text_center(),
        TableAlign::Right => cell.justify_end().text_right(),
    }
}

fn file_underline_style(palette: &GestuPalette) -> UnderlineStyle {
    UnderlineStyle {
        thickness: px(1.0),
        color: Some(argb_alpha(palette.primary, 0.55)),
        wavy: false,
    }
}

/// Safely merges detected local-file underlines into sorted, non-overlapping base highlights
/// so `StyledText::with_highlights` always receives strictly ordered, disjoint ranges.
fn merge_file_highlights(
    base_runs: &[(Range<usize>, HighlightStyle)],
    file_ranges: &[Range<usize>],
    file_color: Hsla,
    file_underline: UnderlineStyle,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if file_ranges.is_empty() {
        return base_runs.to_vec();
    }
    let mut points: Vec<usize> = Vec::with_capacity((base_runs.len() + file_ranges.len()) * 2);
    for (r, _) in base_runs {
        if r.start < r.end {
            points.push(r.start);
            points.push(r.end);
        }
    }
    for r in file_ranges {
        if r.start < r.end {
            points.push(r.start);
            points.push(r.end);
        }
    }
    points.sort_unstable();
    points.dedup();

    let mut merged: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(points.len());
    for pair in points.windows(2) {
        let a = pair[0];
        let b = pair[1];
        if a >= b {
            continue;
        }
        let base_hl = base_runs
            .iter()
            .find(|(r, _)| r.start <= a && b <= r.end)
            .map(|(_, hl)| *hl);
        let in_file = file_ranges.iter().any(|r| r.start <= a && b <= r.end);
        if base_hl.is_none() && !in_file {
            continue;
        }
        let mut hl = base_hl.unwrap_or_default();
        if in_file {
            if hl.color.is_none() {
                hl.color = Some(file_color);
            }
            if hl.underline.is_none() {
                hl.underline = Some(file_underline);
            }
        }
        merged.push((a..b, hl));
    }
    merged
}

fn render_rich_text(
    rt: &RichText,
    ctx: &mut RenderCtx<'_, '_>,
    allow_bare_names: bool,
) -> AnyElement {
    let palette = ctx.palette;
    let el_id = ctx.alloc_id("rt");
    let doc_order = ctx.alloc_doc_order();

    let mut base_highlights: Vec<(Range<usize>, HighlightStyle)> =
        Vec::with_capacity(rt.runs.len());
    let mut font_overrides: Vec<(Range<usize>, SharedString)> = Vec::new();
    let mut code_ranges: Vec<Range<usize>> = Vec::new();
    let mut claimed_link_ranges: Vec<Range<usize>> = Vec::new();
    let mut interactive_ranges: Vec<InteractiveRange> = Vec::new();

    for run in &rt.runs {
        let mut hl = HighlightStyle::default();
        if run.style.bold {
            hl.font_weight = Some(FontWeight::BOLD);
        }
        if run.style.italic {
            hl.font_style = Some(FontStyle::Italic);
        }
        if run.style.strikethrough {
            hl.strikethrough = Some(StrikethroughStyle {
                thickness: px(1.2),
                color: Some(argb_to_hsla(palette.on_surface_variant)),
            });
            hl.color = Some(argb_to_hsla(palette.on_surface_variant));
        }
        if run.style.code {
            hl.color = Some(argb_to_hsla(palette.primary));
            hl.background_color = Some(argb_alpha(
                palette.on_background,
                if palette.dark { 0.10 } else { 0.07 },
            ));
            font_overrides.push((run.range.clone(), SharedString::from("JetBrains Mono")));
            code_ranges.push(run.range.clone());
        }
        if run.style.math {
            hl.color = Some(argb_to_hsla(palette.secondary));
            hl.background_color = Some(argb_alpha(palette.secondary, 0.10));
            font_overrides.push((run.range.clone(), SharedString::from("JetBrains Mono")));
        }
        if let Some(url) = &run.style.link {
            hl.color = Some(argb_to_hsla(palette.primary));
            hl.underline = Some(UnderlineStyle {
                thickness: px(1.0),
                color: Some(argb_alpha(palette.primary, 0.75)),
                wavy: false,
            });
            let resolved_target = if is_safe_external_url(url) {
                Some(TextTarget::ExternalUrl(url.clone()))
            } else if let Some(path) = parse_file_url(url) {
                Some(TextTarget::LocalPath(path))
            } else {
                resolve_candidate_path(url, &ctx.base_dirs, true).map(TextTarget::LocalPath)
            };
            if let Some(target) = resolved_target {
                if let Some(prev) = interactive_ranges.last_mut()
                    && prev.target == target
                    && prev.range.end == run.range.start
                {
                    prev.range.end = run.range.end;
                    if let Some(last_claimed) = claimed_link_ranges.last_mut() {
                        last_claimed.end = run.range.end;
                    }
                } else {
                    claimed_link_ranges.push(run.range.clone());
                    interactive_ranges.push(InteractiveRange {
                        range: run.range.clone(),
                        target,
                    });
                }
            }
        }
        base_highlights.push((run.range.clone(), hl));
    }

    // Detect local file/folder paths in non-link spans (inline code, absolute paths,
    // relative paths, and listed filenames/folders inside bullets & tables).
    let detected = detect_local_paths_in_text(
        &rt.text,
        &claimed_link_ranges,
        &code_ranges,
        &ctx.base_dirs,
        allow_bare_names,
    );
    let mut detected_ranges: Vec<Range<usize>> = Vec::with_capacity(detected.len());
    for span in detected.iter() {
        detected_ranges.push(span.range.clone());
        interactive_ranges.push(InteractiveRange {
            range: span.range.clone(),
            target: TextTarget::LocalPath(span.resolved.clone()),
        });
    }
    interactive_ranges.sort_by_key(|ir| ir.range.start);

    let final_highlights = merge_file_highlights(
        &base_highlights,
        &detected_ranges,
        argb_to_hsla(palette.primary),
        file_underline_style(palette),
    );

    let mut styled = StyledText::new(rt.text.clone());
    if !final_highlights.is_empty() {
        styled = styled.with_highlights(final_highlights);
    }
    if !font_overrides.is_empty() {
        styled = styled.with_font_family_overrides(font_overrides);
    }

    SelectableRichText::new(
        el_id,
        rt.text.clone(),
        styled,
        doc_order,
        selection_highlight_color(palette),
    )
    .with_interactive_ranges(interactive_ranges, ctx.on_file_context_menu.clone())
    .into_any_element()
}

fn is_safe_external_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
}

// =============================================================================
// Lightweight Syntax Highlighter
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxTokenKind {
    Keyword,
    String,
    Comment,
    Number,
    TypeOrKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxSpan {
    pub range: Range<usize>,
    pub kind: SyntaxTokenKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyntaxLang {
    Rust,
    Kotlin,
    Python,
    JsTs,
    Json,
    Sql,
    PowerShell,
    Bash,
    HtmlCss,
    Plain,
}

fn detect_syntax_lang(lang: &str) -> SyntaxLang {
    match lang.trim().to_ascii_lowercase().as_str() {
        "rs" | "rust" => SyntaxLang::Rust,
        "kt" | "kts" | "kotlin" => SyntaxLang::Kotlin,
        "py" | "python" | "python3" => SyntaxLang::Python,
        "js" | "jsx" | "ts" | "tsx" | "javascript" | "typescript" => SyntaxLang::JsTs,
        "json" | "jsonc" => SyntaxLang::Json,
        "sql" | "sqlite" | "postgres" | "mysql" => SyntaxLang::Sql,
        "ps1" | "pwsh" | "powershell" => SyntaxLang::PowerShell,
        "sh" | "bash" | "zsh" | "shell" => SyntaxLang::Bash,
        "html" | "xml" | "svg" | "css" => SyntaxLang::HtmlCss,
        _ => SyntaxLang::Plain,
    }
}

fn is_keyword(lang: SyntaxLang, word: &str) -> bool {
    match lang {
        SyntaxLang::Rust => matches!(
            word,
            "fn" | "let"
                | "mut"
                | "pub"
                | "struct"
                | "enum"
                | "impl"
                | "trait"
                | "use"
                | "mod"
                | "match"
                | "if"
                | "else"
                | "for"
                | "while"
                | "loop"
                | "return"
                | "async"
                | "await"
                | "move"
                | "const"
                | "static"
                | "where"
                | "type"
                | "ref"
                | "self"
                | "Self"
                | "true"
                | "false"
                | "break"
                | "continue"
                | "in"
                | "as"
                | "unsafe"
        ),
        SyntaxLang::Kotlin => matches!(
            word,
            "fun"
                | "val"
                | "var"
                | "class"
                | "data"
                | "sealed"
                | "interface"
                | "object"
                | "package"
                | "import"
                | "when"
                | "if"
                | "else"
                | "for"
                | "while"
                | "return"
                | "suspend"
                | "private"
                | "public"
                | "internal"
                | "override"
                | "companion"
                | "null"
                | "true"
                | "false"
                | "in"
                | "is"
                | "as"
                | "try"
                | "catch"
        ),
        SyntaxLang::Python => matches!(
            word,
            "def"
                | "class"
                | "import"
                | "from"
                | "as"
                | "if"
                | "elif"
                | "else"
                | "for"
                | "while"
                | "return"
                | "yield"
                | "async"
                | "await"
                | "with"
                | "try"
                | "except"
                | "finally"
                | "raise"
                | "pass"
                | "break"
                | "continue"
                | "and"
                | "or"
                | "not"
                | "in"
                | "is"
                | "lambda"
                | "True"
                | "False"
                | "None"
        ),
        SyntaxLang::JsTs => matches!(
            word,
            "function"
                | "const"
                | "let"
                | "var"
                | "class"
                | "interface"
                | "type"
                | "enum"
                | "import"
                | "export"
                | "from"
                | "default"
                | "if"
                | "else"
                | "for"
                | "while"
                | "switch"
                | "case"
                | "return"
                | "async"
                | "await"
                | "new"
                | "try"
                | "catch"
                | "throw"
                | "typeof"
                | "null"
                | "undefined"
                | "true"
                | "false"
        ),
        SyntaxLang::Json => matches!(word, "true" | "false" | "null"),
        SyntaxLang::Sql => {
            let up = word.to_ascii_uppercase();
            matches!(
                up.as_str(),
                "SELECT"
                    | "FROM"
                    | "WHERE"
                    | "INSERT"
                    | "INTO"
                    | "VALUES"
                    | "UPDATE"
                    | "SET"
                    | "DELETE"
                    | "CREATE"
                    | "TABLE"
                    | "DROP"
                    | "ALTER"
                    | "JOIN"
                    | "LEFT"
                    | "RIGHT"
                    | "INNER"
                    | "ON"
                    | "GROUP"
                    | "ORDER"
                    | "BY"
                    | "LIMIT"
                    | "AND"
                    | "OR"
                    | "NOT"
                    | "NULL"
                    | "AS"
                    | "DISTINCT"
                    | "INDEX"
            )
        }
        SyntaxLang::PowerShell => {
            let low = word.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "function"
                    | "param"
                    | "if"
                    | "elseif"
                    | "else"
                    | "foreach"
                    | "for"
                    | "while"
                    | "switch"
                    | "return"
                    | "try"
                    | "catch"
                    | "finally"
                    | "throw"
                    | "filter"
                    | "class"
                    | "using"
            )
        }
        SyntaxLang::Bash => matches!(
            word,
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "for"
                | "while"
                | "do"
                | "done"
                | "case"
                | "esac"
                | "function"
                | "local"
                | "export"
                | "return"
                | "in"
                | "exit"
                | "echo"
        ),
        SyntaxLang::HtmlCss => matches!(
            word,
            "div"
                | "span"
                | "html"
                | "head"
                | "body"
                | "script"
                | "style"
                | "section"
                | "button"
                | "input"
                | "display"
                | "flex"
                | "grid"
                | "color"
                | "background"
                | "padding"
                | "margin"
                | "border"
        ),
        SyntaxLang::Plain => false,
    }
}

/// Tokenize code into sorted, non-overlapping highlight spans.
pub fn highlight_code(code: &str, lang: &str) -> Vec<SyntaxSpan> {
    let lang = detect_syntax_lang(lang);
    if lang == SyntaxLang::Plain || code.is_empty() {
        return Vec::new();
    }

    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut spans = Vec::new();

    while i < len {
        let b = bytes[i];

        // Line comments: //, #, --
        let is_line_comment = match lang {
            SyntaxLang::Rust | SyntaxLang::Kotlin | SyntaxLang::JsTs => {
                b == b'/' && i + 1 < len && bytes[i + 1] == b'/'
            }
            SyntaxLang::Python | SyntaxLang::Bash | SyntaxLang::PowerShell => b == b'#',
            SyntaxLang::Sql => b == b'-' && i + 1 < len && bytes[i + 1] == b'-',
            _ => false,
        };
        if is_line_comment {
            let start = i;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            spans.push(SyntaxSpan {
                range: start..i,
                kind: SyntaxTokenKind::Comment,
            });
            continue;
        }

        // Block comments: /* ... */ or <!-- ... -->
        if matches!(
            lang,
            SyntaxLang::Rust
                | SyntaxLang::Kotlin
                | SyntaxLang::JsTs
                | SyntaxLang::HtmlCss
                | SyntaxLang::Sql
        ) && b == b'/'
            && i + 1 < len
            && bytes[i + 1] == b'*'
        {
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            spans.push(SyntaxSpan {
                range: start..i,
                kind: SyntaxTokenKind::Comment,
            });
            continue;
        }
        if lang == SyntaxLang::HtmlCss && code[i..].starts_with("<!--") {
            let start = i;
            if let Some(end_off) = code[i + 4..].find("-->") {
                i = i + 4 + end_off + 3;
            } else {
                i = len;
            }
            spans.push(SyntaxSpan {
                range: start..i,
                kind: SyntaxTokenKind::Comment,
            });
            continue;
        }

        // Strings: "...", '...', `...`
        if b == b'"'
            || (b == b'\'' && lang != SyntaxLang::Rust)
            || (b == b'`' && lang == SyntaxLang::JsTs)
        {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' && quote != b'`' {
                    break;
                }
                i += 1;
            }
            // In JSON, a double-quoted string followed by ':' is an object key
            let kind = if lang == SyntaxLang::Json {
                let mut peek = i;
                while peek < len && bytes[peek].is_ascii_whitespace() {
                    peek += 1;
                }
                if peek < len && bytes[peek] == b':' {
                    SyntaxTokenKind::TypeOrKey
                } else {
                    SyntaxTokenKind::String
                }
            } else {
                SyntaxTokenKind::String
            };
            spans.push(SyntaxSpan {
                range: start..i,
                kind,
            });
            continue;
        }

        // PowerShell / Bash variables ($foo)
        if matches!(lang, SyntaxLang::PowerShell | SyntaxLang::Bash)
            && b == b'$'
            && i + 1 < len
            && (bytes[i + 1].is_ascii_alphanumeric() || bytes[i + 1] == b'_')
        {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            spans.push(SyntaxSpan {
                range: start..i,
                kind: SyntaxTokenKind::TypeOrKey,
            });
            continue;
        }

        // Numbers
        if b.is_ascii_digit()
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            let start = i;
            if b == b'0' && i + 1 < len && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
                i += 2;
                while i < len && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
                    i += 1;
                }
            } else {
                while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'.' || bytes[i] == b'_')
                {
                    i += 1;
                }
            }
            spans.push(SyntaxSpan {
                range: start..i,
                kind: SyntaxTokenKind::Number,
            });
            continue;
        }

        // Identifiers / Keywords / Types
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &code[start..i];
            if is_keyword(lang, word) {
                spans.push(SyntaxSpan {
                    range: start..i,
                    kind: SyntaxTokenKind::Keyword,
                });
            } else if matches!(
                lang,
                SyntaxLang::Rust | SyntaxLang::Kotlin | SyntaxLang::JsTs
            ) && word.len() >= 2
                && word.as_bytes()[0].is_ascii_uppercase()
                && word.bytes().any(|c| c.is_ascii_lowercase())
            {
                spans.push(SyntaxSpan {
                    range: start..i,
                    kind: SyntaxTokenKind::TypeOrKey,
                });
            }
            continue;
        }

        let ch = code[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }

    spans
}

static WIDGET_CODE_OPEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static WIDGET_SAVED_IDS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn widget_code_open() -> &'static Mutex<HashSet<String>> {
    WIDGET_CODE_OPEN.get_or_init(|| Mutex::new(HashSet::new()))
}

fn widget_saved_ids() -> &'static Mutex<HashSet<String>> {
    WIDGET_SAVED_IDS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// A ```gestu-widget card upgraded to Android `LiveWidgetCard` polish:
/// 20px radius, subtle accent border, circular 32px icon badge, title + "Sandboxed" caption,
/// frost LIVE pill, View/Hide code toggle with recessed `surface_container_lowest` monospace pane,
/// shield row for sanitizer findings, streaming indicator, and Open Live Window / Save to Studio / Copy HTML actions.
fn render_widget_card(
    code: &str,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
    id: SharedString,
    streaming: bool,
) -> AnyElement {
    let sem = GestuSemantics::for_palette(palette);
    let (title, notes): (String, Vec<&'static str>) = if streaming {
        // Never run the full HTML sanitizer or JSON spec expander mid-stream on every token.
        (
            crate::live_widget::peek_title(code).unwrap_or_else(|| "Live Widget".to_string()),
            Vec::new(),
        )
    } else {
        let w = crate::live_widget::sanitize_cached(code);
        (
            w.title.clone().unwrap_or_else(|| "Live Widget".to_string()),
            w.findings.iter().map(|f| f.note()).collect(),
        )
    };
    let id_str = id.to_string();
    let show_code = !streaming && lock_recover(&widget_code_open()).contains(&id_str);
    let is_saved = lock_recover(&widget_saved_ids()).contains(&id_str);

    let source_open = code.to_string();
    let source_save = code.to_string();
    let source_copy = code.to_string();
    let title_save = title.clone();
    let id_toggle = id_str.clone();
    let id_save_mark = id_str.clone();
    let pal = palette.clone();
    let line_count = code.lines().count().max(1);

    let open_btn_id = SharedString::from(format!("{id_str}-open"));
    let save_btn_id = SharedString::from(format!("{id_str}-save"));
    let copy_btn_id = SharedString::from(format!("{id_str}-copy"));
    let code_btn_id = SharedString::from(format!("{id_str}-code"));

    div()
        .w_full()
        .min_w_0()
        .my(px(6.0))
        .rounded(px(20.0))
        .border_1()
        .border_color(argb_alpha(palette.primary, 0.34))
        .bg(argb_to_hsla(palette.surface_container_low))
        .overflow_hidden()
        .flex()
        .flex_col()
        // Header row: 32px circular icon badge, Title + "Sandboxed" caption, frost LIVE pill, View/Hide code toggle
        .child(
            div()
                .w_full()
                .px(px(GestuSpacing::LG))
                .pt(px(GestuSpacing::MD))
                .pb(px(GestuSpacing::SM))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(GestuSpacing::MD))
                .child(
                    div()
                        .w(px(32.0))
                        .h(px(32.0))
                        .flex_shrink_0()
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.primary))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(
                            IconName::Sparkles,
                            px(16.0),
                            argb_to_hsla(palette.on_primary),
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(title),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("Sandboxed · Offline mini-app"),
                        ),
                )
                // Frost LIVE pill (secondary_container + dot)
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(9.0))
                        .py(px(3.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.secondary_container))
                        .border_1()
                        .border_color(argb_alpha(palette.secondary, 0.35))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .w(px(6.0))
                                .h(px(6.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(palette.secondary)),
                        )
                        .child(
                            div()
                                .font_family("JetBrains Mono")
                                .text_size(px(10.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(argb_to_hsla(palette.on_secondary_container))
                                .child(if streaming { "BUILDING" } else { "LIVE" }),
                        ),
                )
                .when(!streaming, |hdr| {
                    hdr.child(
                        div()
                            .id(code_btn_id)
                            .cursor_pointer()
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(GestuRadius::SMALL))
                            .bg(if show_code {
                                argb_to_hsla(palette.secondary_container)
                            } else {
                                argb_to_hsla(palette.surface_container)
                            })
                            .border_1()
                            .border_color(line)
                            .hover(|s| s.opacity(0.90))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.0))
                            .text_color(if show_code {
                                argb_to_hsla(palette.on_secondary_container)
                            } else {
                                argb_to_hsla(palette.on_surface_variant)
                            })
                            .on_click(move |_, _, app| {
                                let mut set = lock_recover(&widget_code_open());
                                if !set.remove(&id_toggle) {
                                    set.insert(id_toggle.clone());
                                }
                                app.refresh_windows();
                            })
                            .child(icon(
                                IconName::Code,
                                px(12.0),
                                if show_code {
                                    argb_to_hsla(palette.on_secondary_container)
                                } else {
                                    argb_to_hsla(palette.on_surface_variant)
                                },
                            ))
                            .child(if show_code { "Hide code" } else { "View code" }),
                    )
                }),
        )
        // Body: Streaming indicator vs Ready status & actions
        .child(if streaming {
            div()
                .w_full()
                .px(px(GestuSpacing::LG))
                .pb(px(GestuSpacing::LG))
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::SM))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("Assembling live widget…"),
                        )
                        .child(
                            div()
                                .font_family("JetBrains Mono")
                                .text_size(px(11.0))
                                .text_color(argb_to_hsla(palette.secondary))
                                .child(format!("{line_count} lines written")),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(4.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.surface_container_highest))
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(gpui_kit::relative(
                                    ((line_count as f32) / 140.0).clamp(0.15, 0.92),
                                ))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(palette.secondary)),
                        ),
                )
                .into_any_element()
        } else {
            div()
                .w_full()
                .px(px(GestuSpacing::LG))
                .pb(px(GestuSpacing::MD))
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::SM))
                .child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(18.0))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("Runs right here, offline and sandboxed. Its controls can send follow-ups straight to Gestu."),
                )
                // Shield row for sanitizer findings
                .when(!notes.is_empty(), |el| {
                    el.child(
                        div()
                            .w_full()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(GestuRadius::SMALL))
                            .bg(argb_to_hsla(palette.surface_container))
                            .border_1()
                            .border_color(line)
                            .flex()
                            .flex_row()
                            .items_start()
                            .gap(px(7.0))
                            .child(
                                div().mt(px(1.0)).flex_shrink_0().child(icon(
                                    IconName::Shield,
                                    px(13.0),
                                    argb_to_hsla(palette.tertiary),
                                )),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(11.0))
                                    .line_height(px(16.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(notes.join(" · ")),
                            ),
                    )
                })
                // The widget itself, live in the transcript (a WebView2 window placed over this box).
                .child(crate::inline_widget::inline_area(&id_str, code, palette))
                // Action Buttons Row: Open Live Window, Save to Studio, Copy HTML
                .child(
                    div()
                        .pt(px(2.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(GestuSpacing::SM))
                        .child(
                            div()
                                .id(open_btn_id)
                                .cursor_pointer()
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(palette.primary))
                                .hover(|s| s.opacity(0.90))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_primary))
                                .on_click(move |_, _, _| {
                                    crate::live_widget::open_from_card(&source_open, &pal);
                                })
                                .child(icon(
                                    IconName::ExternalLink,
                                    px(13.0),
                                    argb_to_hsla(palette.on_primary),
                                ))
                                .child("Open Live Window"),
                        )
                        .child(
                            div()
                                .id(save_btn_id)
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(7.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(if is_saved {
                                    argb_to_hsla(sem.status_ok_container)
                                } else {
                                    argb_to_hsla(palette.surface_container)
                                })
                                .border_1()
                                .border_color(if is_saved {
                                    argb_alpha(sem.status_ok, 0.45)
                                } else {
                                    line
                                })
                                .hover(|s| s.opacity(0.90))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if is_saved {
                                    argb_to_hsla(sem.on_status_ok_container)
                                } else {
                                    argb_to_hsla(palette.on_background)
                                })
                                .on_click(move |_, _, app| {
                                    crate::ui::studio::save_live_widget_to_studio(
                                        &title_save,
                                        &source_save,
                                    );
                                    lock_recover(&widget_saved_ids()
                                        )
                                        .insert(id_save_mark.clone());
                                    app.refresh_windows();
                                })
                                .child(icon(
                                    if is_saved {
                                        IconName::Check
                                    } else {
                                        IconName::Bookmark
                                    },
                                    px(12.5),
                                    if is_saved {
                                        argb_to_hsla(sem.on_status_ok_container)
                                    } else {
                                        argb_to_hsla(palette.primary)
                                    },
                                ))
                                .child(if is_saved {
                                    "Saved to Studio"
                                } else {
                                    "Save to Studio"
                                }),
                        )
                        .child(
                            div()
                                .id(copy_btn_id)
                                .cursor_pointer()
                                .px(px(11.0))
                                .py(px(7.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(palette.surface_container))
                                .border_1()
                                .border_color(line)
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(12.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .on_click(move |_, _, app| {
                                    app.write_to_clipboard(ClipboardItem::new_string(
                                        source_copy.clone(),
                                    ));
                                })
                                .child(icon(
                                    IconName::Copy,
                                    px(12.5),
                                    argb_to_hsla(palette.on_surface_variant),
                                ))
                                .child("Copy HTML"),
                        ),
                )
                .into_any_element()
        })
        // Collapsible recessed monospace HTML source pane
        .when(show_code, |card| {
            card.child(
                div()
                    .w_full()
                    .border_t_1()
                    .border_color(line)
                    .bg(argb_to_hsla(palette.surface_container_lowest))
                    .max_h(px(260.0))
                    .overflow_y_scrollbar()
                    .p(px(GestuSpacing::MD))
                    .font_family("JetBrains Mono")
                    .text_size(px(11.5))
                    .line_height(px(17.0))
                    .text_color(argb_to_hsla(palette.on_background))
                    .child(code.to_string()),
            )
        })
        .into_any_element()
}

/// A ```gestu-art drawing: the sanitised SVG edge to edge, its title and a quiet "drawn by Gestu"
/// line beneath (Android `ArtCard`). While the fence is still arriving the card shows its
/// sketching state; a drawing that cannot be made safe shows a one-line note instead of vanishing.
fn render_art_card(
    code: &str,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
    is_streaming: bool,
) -> AnyElement {
    let closed = code.to_ascii_lowercase().contains("</svg>");
    let frame = div()
        .w_full()
        .min_w_0()
        .rounded(px(14.0))
        .border_1()
        .border_color(line)
        .bg(argb_to_hsla(palette.surface_container_low))
        .overflow_hidden()
        .my(px(4.0))
        .flex()
        .flex_col();
    if !closed && is_streaming {
        return frame
            .child(
                div()
                    .w_full()
                    .h(px(180.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(argb_alpha(palette.primary, 0.06))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("Sketching…"),
                    ),
            )
            .into_any_element();
    }
    let Some(art) = crate::svg_art::sanitize(code) else {
        return frame
            .child(
                div()
                    .px(px(12.0))
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child("This drawing could not be shown safely."),
            )
            .into_any_element();
    };
    let image = crate::svg_art::art_image(&art);
    let caption = art
        .title
        .clone()
        .unwrap_or_else(|| "Illustration".to_string());
    let ratio = art.aspect_ratio;
    frame
        .child(
            div().w_full().child(
                gpui_kit::img(gpui_kit::ImageSource::Image(image))
                    .w_full()
                    .h(px(640.0 / ratio))
                    .max_h(px(420.0))
                    .object_fit(gpui_kit::ObjectFit::Contain),
            ),
        )
        .child(
            div()
                .px(px(12.0))
                .py(px(8.0))
                .border_t_1()
                .border_color(line)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(caption),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.0))
                        .text_color(argb_alpha(palette.on_surface_variant, 0.8))
                        .child(if art.removed {
                            "Drawn by Gestu · cleaned"
                        } else {
                            "Drawn by Gestu"
                        }),
                ),
        )
        .into_any_element()
}

/// Highlight spans by (language, code), so a finished code block is tokenised once rather than on
/// every streaming frame (returns a shared `Arc<[SyntaxSpan]>` to avoid per-frame deep clones).
fn cached_highlight(code: &str, lang: &str) -> Arc<[SyntaxSpan]> {
    use std::collections::HashMap;
    use std::hash::{Hash, Hasher};
    use std::sync::Mutex;
    static CACHE: Mutex<Option<HashMap<u64, Arc<[SyntaxSpan]>>>> = Mutex::new(None);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    lang.hash(&mut h);
    code.hash(&mut h);
    let key = h.finish();
    if let Some(hit) = lock_recover(&CACHE).as_ref().and_then(|m| m.get(&key)) {
        return Arc::clone(hit);
    }
    let spans: Arc<[SyntaxSpan]> = Arc::from(highlight_code(code, lang));
    let mut guard = lock_recover(&CACHE);
    let map = guard.get_or_insert_with(HashMap::new);
    if map.len() >= 256 {
        map.clear();
    }
    map.insert(key, Arc::clone(&spans));
    spans
}

fn render_highlighted_code(code: &str, lang: &str, ctx: &mut RenderCtx<'_, '_>) -> AnyElement {
    let palette = ctx.palette;
    let el_id = ctx.alloc_id("code-text");
    let doc_order = ctx.alloc_doc_order();
    let spans = cached_highlight(code, lang);
    let base_highlights: Vec<(Range<usize>, HighlightStyle)> = spans
        .iter()
        .map(|s| {
            let mut hl = HighlightStyle::default();
            match s.kind {
                SyntaxTokenKind::Keyword => {
                    hl.color = Some(argb_to_hsla(palette.primary));
                    hl.font_weight = Some(FontWeight::SEMIBOLD);
                }
                SyntaxTokenKind::String => {
                    hl.color = Some(argb_to_hsla(palette.tertiary));
                }
                SyntaxTokenKind::Comment => {
                    hl.color = Some(argb_alpha(palette.on_surface_variant, 0.78));
                    hl.font_style = Some(FontStyle::Italic);
                }
                SyntaxTokenKind::Number | SyntaxTokenKind::TypeOrKey => {
                    hl.color = Some(argb_to_hsla(palette.secondary));
                }
            }
            (s.range.clone(), hl)
        })
        .collect();

    // Detect file paths inside plain/console/shell code blocks (e.g. `dir`, `ls`, `tree`, `git status`)
    // as well as absolute paths inside any code block so listed files are right-clickable.
    let allow_bare = lang.trim().is_empty()
        || matches!(
            lang.trim().to_ascii_lowercase().as_str(),
            "text"
                | "txt"
                | "plain"
                | "log"
                | "console"
                | "shell"
                | "powershell"
                | "ps1"
                | "pwsh"
                | "bash"
                | "sh"
                | "cmd"
                | "bat"
                | "tree"
                | "diff"
        );
    let detected = detect_local_paths_in_text(code, &[], &[], &ctx.base_dirs, allow_bare);
    let mut file_ranges: Vec<Range<usize>> = Vec::with_capacity(detected.len());
    let mut interactive_ranges: Vec<InteractiveRange> = Vec::with_capacity(detected.len());
    for span in detected.iter() {
        file_ranges.push(span.range.clone());
        interactive_ranges.push(InteractiveRange {
            range: span.range.clone(),
            target: TextTarget::LocalPath(span.resolved.clone()),
        });
    }

    let final_highlights = merge_file_highlights(
        &base_highlights,
        &file_ranges,
        argb_to_hsla(palette.primary),
        file_underline_style(palette),
    );
    let mut styled = StyledText::new(code.to_string());
    if !final_highlights.is_empty() {
        styled = styled.with_highlights(final_highlights);
    }

    SelectableRichText::new(
        el_id,
        code.to_string(),
        styled,
        doc_order,
        selection_highlight_color(palette),
    )
    .with_interactive_ranges(interactive_ranges, ctx.on_file_context_menu.clone())
    .into_any_element()
}

// =============================================================================
// LaTeX Math Formatter & Emoji Shortcode Expander
// =============================================================================

/// Convert common LaTeX math expressions into clean Unicode typography.
pub fn format_latex_math(tex: &str) -> String {
    let mut s = tex.trim().to_string();

    // Expand \frac{a}{b} -> (a)/(b) (or a/b for single-token args)
    while let Some(pos) = s.find("\\frac") {
        let rest = &s[pos + 5..];
        if let Some((num, after_num)) = take_latex_group(rest)
            && let Some((den, after_den)) = take_latex_group(after_num)
        {
            let num_f = format_latex_math(&num);
            let den_f = format_latex_math(&den);
            let num_wrap = if num_f.contains(' ') || num_f.contains('+') || num_f.contains('-') {
                format!("({num_f})")
            } else {
                num_f
            };
            let den_wrap = if den_f.contains(' ') || den_f.contains('+') || den_f.contains('-') {
                format!("({den_f})")
            } else {
                den_f
            };
            let consumed = s.len() - after_den.len();
            s.replace_range(pos..consumed, &format!("{num_wrap}/{den_wrap}"));
        } else {
            break;
        }
    }

    // Expand \sqrt{x} -> √(x) or √x
    while let Some(pos) = s.find("\\sqrt") {
        let rest = &s[pos + 5..];
        if let Some((inner, after)) = take_latex_group(rest) {
            let inner_f = format_latex_math(&inner);
            let repl = if inner_f.chars().count() == 1 {
                format!("√{inner_f}")
            } else {
                format!("√({inner_f})")
            };
            let consumed = s.len() - after.len();
            s.replace_range(pos..consumed, &repl);
        } else {
            s.replace_range(pos..pos + 5, "√");
        }
    }

    // Unwrap \text{...}, \mathrm{...}, \mathbf{...}, \mathit{...}
    for cmd in [
        "\\text",
        "\\mathrm",
        "\\mathbf",
        "\\mathit",
        "\\operatorname",
    ] {
        while let Some(pos) = s.find(cmd) {
            let rest = &s[pos + cmd.len()..];
            if let Some((inner, after)) = take_latex_group(rest) {
                let consumed = s.len() - after.len();
                s.replace_range(pos..consumed, &inner);
            } else {
                break;
            }
        }
    }

    // Blackboard bold sets
    for (pat, rep) in [
        ("\\mathbb{R}", "ℝ"),
        ("\\mathbb{N}", "ℕ"),
        ("\\mathbb{Z}", "ℤ"),
        ("\\mathbb{Q}", "ℚ"),
        ("\\mathbb{C}", "ℂ"),
    ] {
        s = s.replace(pat, rep);
    }

    // Strip sizing & spacing commands
    for cmd in ["\\left", "\\right", "\\displaystyle", "\\textstyle"] {
        s = s.replace(cmd, "");
    }
    for sp in ["\\qquad", "\\quad", "\\;", "\\:", "\\,"] {
        s = s.replace(sp, " ");
    }
    s = s.replace("\\!", "");

    // Replace named LaTeX commands (longest names first to avoid prefix collisions)
    const SYMBOLS: &[(&str, &str)] = &[
        ("\\Leftrightarrow", "⇔"),
        ("\\leftrightarrow", "↔"),
        ("\\Rightarrow", "⇒"),
        ("\\Leftarrow", "⇐"),
        ("\\rightarrow", "→"),
        ("\\leftarrow", "←"),
        ("\\subseteq", "⊆"),
        ("\\supseteq", "⊇"),
        ("\\emptyset", "∅"),
        ("\\epsilon", "ε"),
        ("\\varepsilon", "ε"),
        ("\\partial", "∂"),
        ("\\approx", "≈"),
        ("\\propto", "∝"),
        ("\\subset", "⊂"),
        ("\\supset", "⊃"),
        ("\\forall", "∀"),
        ("\\exists", "∃"),
        ("\\lambda", "λ"),
        ("\\Lambda", "Λ"),
        ("\\varphi", "φ"),
        ("\\omega", "ω"),
        ("\\Omega", "Ω"),
        ("\\sigma", "σ"),
        ("\\Sigma", "Σ"),
        ("\\theta", "θ"),
        ("\\Theta", "Θ"),
        ("\\gamma", "γ"),
        ("\\Gamma", "Γ"),
        ("\\delta", "δ"),
        ("\\Delta", "Δ"),
        ("\\alpha", "α"),
        ("\\kappa", "κ"),
        ("\\upsilon", "υ"),
        ("\\nabla", "∇"),
        ("\\infty", "∞"),
        ("\\equiv", "≡"),
        ("\\notin", "∉"),
        ("\\times", "×"),
        ("\\cdots", "⋯"),
        ("\\ldots", "…"),
        ("\\dots", "…"),
        ("\\circ", "°"),
        ("\\beta", "β"),
        ("\\zeta", "ζ"),
        ("\\iota", "ι"),
        ("\\cdot", "·"),
        ("\\prod", "∏"),
        ("\\neq", "≠"),
        ("\\leq", "≤"),
        ("\\geq", "≥"),
        ("\\sim", "∼"),
        ("\\div", "÷"),
        ("\\sum", "∑"),
        ("\\int", "∫"),
        ("\\cup", "∪"),
        ("\\cap", "∩"),
        ("\\eta", "η"),
        ("\\rho", "ρ"),
        ("\\tau", "τ"),
        ("\\phi", "φ"),
        ("\\Phi", "Φ"),
        ("\\chi", "χ"),
        ("\\psi", "ψ"),
        ("\\Psi", "Ψ"),
        ("\\pm", "±"),
        ("\\mp", "∓"),
        ("\\le", "≤"),
        ("\\ge", "≥"),
        ("\\ne", "≠"),
        ("\\in", "∈"),
        ("\\to", "→"),
        ("\\pi", "π"),
        ("\\Pi", "Π"),
        ("\\mu", "μ"),
        ("\\nu", "ν"),
        ("\\xi", "ξ"),
        ("\\Xi", "Ξ"),
    ];
    for &(cmd, sym) in SYMBOLS {
        s = replace_latex_command(&s, cmd, sym);
    }

    // Apply superscripts (^x / ^{...}) and subscripts (_x / _{...})
    apply_scripts(&s)
}

fn take_latex_group(input: &str) -> Option<(String, &str)> {
    let trimmed = input.trim_start();
    if let Some(after_brace) = trimmed.strip_prefix('{') {
        let mut depth = 1usize;
        for (idx, ch) in after_brace.char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((after_brace[..idx].to_string(), &after_brace[idx + 1..]));
                    }
                }
                _ => {}
            }
        }
        None
    } else {
        let ch = trimmed.chars().next()?;
        Some((ch.to_string(), &trimmed[ch.len_utf8()..]))
    }
}

fn replace_latex_command(input: &str, cmd: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(cmd) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + cmd.len()..];
        let boundary_ok = after
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphabetic());
        if boundary_ok {
            out.push_str(replacement);
            // Swallow a single separating space after a command if followed by another symbol
            rest = after;
        } else {
            out.push_str(cmd);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn to_superscript_char(c: char) -> Option<char> {
    match c {
        '0' => Some('⁰'),
        '1' => Some('¹'),
        '2' => Some('²'),
        '3' => Some('³'),
        '4' => Some('⁴'),
        '5' => Some('⁵'),
        '6' => Some('⁶'),
        '7' => Some('⁷'),
        '8' => Some('⁸'),
        '9' => Some('⁹'),
        '+' => Some('⁺'),
        '-' => Some('⁻'),
        '=' => Some('⁼'),
        '(' => Some('⁽'),
        ')' => Some('⁾'),
        'n' => Some('ⁿ'),
        'i' => Some('ⁱ'),
        '°' => Some('°'),
        _ => None,
    }
}

fn to_subscript_char(c: char) -> Option<char> {
    match c {
        '0' => Some('₀'),
        '1' => Some('₁'),
        '2' => Some('₂'),
        '3' => Some('₃'),
        '4' => Some('₄'),
        '5' => Some('₅'),
        '6' => Some('₆'),
        '7' => Some('₇'),
        '8' => Some('₈'),
        '9' => Some('₉'),
        '+' => Some('₊'),
        '-' => Some('₋'),
        '=' => Some('₌'),
        '(' => Some('₍'),
        ')' => Some('₎'),
        'a' => Some('ₐ'),
        'e' => Some('ₑ'),
        'i' => Some('ᵢ'),
        'j' => Some('ⱼ'),
        'k' => Some('ₖ'),
        'm' => Some('ₘ'),
        'n' => Some('ₙ'),
        'o' => Some('ₒ'),
        'p' => Some('ₚ'),
        'r' => Some('ᵣ'),
        's' => Some('ₛ'),
        't' => Some('ₜ'),
        'x' => Some('ₓ'),
        _ => None,
    }
}

fn apply_scripts(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        let ch = rest.chars().next().unwrap();
        if (ch == '^' || ch == '_') && rest.len() > 1 {
            let after_op = &rest[1..];
            if let Some((group, tail)) = take_latex_group(after_op) {
                let mapper = if ch == '^' {
                    to_superscript_char
                } else {
                    to_subscript_char
                };
                if !group.is_empty() && group.chars().all(|c| mapper(c).is_some()) {
                    for c in group.chars() {
                        out.push(mapper(c).unwrap());
                    }
                } else {
                    out.push(ch);
                    if group.chars().count() > 1 {
                        out.push('(');
                        out.push_str(&group);
                        out.push(')');
                    } else {
                        out.push_str(&group);
                    }
                }
                rest = tail;
                continue;
            }
        }
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

/// Expand common `:shortcode:` emoji tokens in prose (never invoked on code).
pub fn expand_emoji_shortcodes(text: &str) -> String {
    if !text.contains(':') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b':' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len()
                && j - start <= 24
                && (bytes[j].is_ascii_alphanumeric()
                    || bytes[j] == b'_'
                    || bytes[j] == b'+'
                    || bytes[j] == b'-')
            {
                j += 1;
            }
            if j > start
                && j < bytes.len()
                && bytes[j] == b':'
                && let Some(emoji) = lookup_emoji(&text[start..j])
            {
                out.push_str(emoji);
                i = j + 1;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn lookup_emoji(code: &str) -> Option<&'static str> {
    match code {
        "rocket" => Some("🚀"),
        "check" | "white_check_mark" => Some("✅"),
        "x" | "cross_mark" => Some("❌"),
        "warning" | "warn" => Some("⚠️"),
        "sparkles" => Some("✨"),
        "fire" => Some("🔥"),
        "bulb" | "idea" => Some("💡"),
        "star" => Some("⭐"),
        "heart" => Some("❤️"),
        "thumbsup" | "+1" => Some("👍"),
        "thumbsdown" | "-1" => Some("👎"),
        "tada" | "party" => Some("🎉"),
        "wrench" => Some("🔧"),
        "bug" => Some("🐛"),
        "memo" | "note" => Some("📝"),
        "lock" => Some("🔒"),
        "unlock" => Some("🔓"),
        "key" => Some("🔑"),
        "clock" | "time" => Some("🕒"),
        "folder" => Some("📁"),
        "eyes" => Some("👀"),
        "zap" | "bolt" => Some("⚡"),
        "gear" => Some("⚙️"),
        "info" | "information_source" => Some("ℹ️"),
        "wave" => Some("👋"),
        "coffee" => Some("☕"),
        "100" => Some("💯"),
        "package" => Some("📦"),
        "shield" => Some("🛡️"),
        "brain" => Some("🧠"),
        "mag" | "search" => Some("🔍"),
        "pin" | "pushpin" => Some("📌"),
        "book" => Some("📖"),
        "chart" => Some("📊"),
        "bell" => Some("🔔"),
        "hourglass" => Some("⏳"),
        _ => None,
    }
}

// =============================================================================
// Markdown Block & Inline AST Parser
// =============================================================================

enum Container {
    Root(Vec<Block>),
    Blockquote(Vec<Block>),
    List {
        next_order: Option<u64>,
        items: Vec<ListItem>,
    },
    ListItem {
        marker: ListMarker,
        task: Option<bool>,
        content: RichText,
        has_primary_content: bool,
        children: Vec<Block>,
    },
    Heading {
        level: u8,
        text: RichText,
    },
    Paragraph(RichText),
    CodeBlock {
        lang: String,
        code: String,
    },
    Table {
        alignments: Vec<TableAlign>,
        headers: Vec<RichText>,
        rows: Vec<Vec<RichText>>,
        current_row: Vec<RichText>,
    },
    TableCell(RichText),
}

fn push_block(stack: &mut [Container], block: Block) {
    match stack.last_mut() {
        Some(Container::Root(blocks)) | Some(Container::Blockquote(blocks)) => {
            blocks.push(block);
        }
        Some(Container::ListItem {
            content,
            has_primary_content,
            children,
            ..
        }) => match block {
            Block::Paragraph(rt) if !*has_primary_content && content.is_empty() => {
                *content = rt;
                *has_primary_content = true;
            }
            other => children.push(other),
        },
        _ => {
            if let Some(Container::Root(blocks)) = stack.first_mut() {
                blocks.push(block);
            }
        }
    }
}

fn append_inline(stack: &mut [Container], text: &str, style: &InlineStyle) {
    if text.is_empty() {
        return;
    }
    match stack.last_mut() {
        Some(Container::Heading { text: rt, .. })
        | Some(Container::Paragraph(rt))
        | Some(Container::TableCell(rt)) => {
            rt.push_str(text, style);
        }
        Some(Container::ListItem {
            content,
            has_primary_content,
            ..
        }) => {
            content.push_str(text, style);
            *has_primary_content = true;
        }
        Some(Container::CodeBlock { code, .. }) => {
            code.push_str(text);
        }
        _ => {}
    }
}

/// Parsed blocks by markdown text. The transcript is redrawn up to 40 times a second while a
/// reply streams; sharing an `Arc<[Block]>` avoids both re-parsing and deep-cloning every
/// earlier message's AST on each frame.
fn cached_context_dirs_from_text(md: &str) -> Vec<PathBuf> {
    use std::collections::HashMap;
    use std::hash::{Hash, Hasher};
    use std::sync::Mutex;
    static CACHE: Mutex<Option<HashMap<(usize, u64), Vec<PathBuf>>>> = Mutex::new(None);
    const CAPACITY: usize = 256;

    let mut h = std::collections::hash_map::DefaultHasher::new();
    md.hash(&mut h);
    let key = (md.len(), h.finish());
    if let Some(hit) = lock_recover(&CACHE)
        .as_ref()
        .and_then(|m| m.get(&key))
        .cloned()
    {
        return hit;
    }
    let dirs = extract_context_dirs_from_text(md);
    let mut guard = lock_recover(&CACHE);
    let map = guard.get_or_insert_with(HashMap::new);
    if map.len() >= CAPACITY {
        map.clear();
    }
    map.insert(key, dirs.clone());
    dirs
}

fn cached_blocks(md: &str) -> Arc<[Block]> {
    use std::collections::HashMap;
    use std::hash::{Hash, Hasher};
    use std::sync::Mutex;
    static CACHE: Mutex<Option<HashMap<u64, Arc<[Block]>>>> = Mutex::new(None);
    const CAPACITY: usize = 512;

    let mut h = std::collections::hash_map::DefaultHasher::new();
    md.hash(&mut h);
    let key = h.finish();
    if let Some(hit) = lock_recover(&CACHE).as_ref().and_then(|m| m.get(&key)) {
        return Arc::clone(hit);
    }
    let blocks: Arc<[Block]> = Arc::from(parse_blocks(md));
    let mut guard = lock_recover(&CACHE);
    let map = guard.get_or_insert_with(HashMap::new);
    if map.len() >= CAPACITY {
        map.clear();
    }
    map.insert(key, Arc::clone(&blocks));
    blocks
}

/// Finds the latest safe top-level block split byte offset in `md` (a blank line outside any
/// open fenced code block or `$$` math block, and not immediately preceding an indented/list
/// continuation). Everything before this offset is immutable while tokens append at the end.
fn split_stable_markdown_prefix(md: &str) -> usize {
    let bytes = md.as_bytes();
    // Tracks opening fence character (b'`' or b'~') and exact fence length (>= 3) so a 4+
    // backtick/tilde fence containing inner triple-backtick fences never splits mid-stream.
    let mut in_fence: Option<(u8, usize)> = None;
    let mut in_math = false;
    let mut last_safe_split = 0usize;
    let mut i = 0usize;
    let mut prev_was_blank = false;

    while i < bytes.len() {
        let line_start = i;
        while i < bytes.len() && bytes[i] != b'\n' {
            i += 1;
        }
        let line_end = i;
        if i < bytes.len() && bytes[i] == b'\n' {
            i += 1;
        }
        let raw_line = &md[line_start..line_end];
        let trimmed = raw_line.trim();

        if let Some((fence_ch, fence_len)) = in_fence {
            if trimmed.len() >= fence_len && trimmed.as_bytes().iter().all(|&b| b == fence_ch) {
                in_fence = None;
            }
            prev_was_blank = false;
            continue;
        }
        if in_math {
            if trimmed == "$$" {
                in_math = false;
            }
            prev_was_blank = false;
            continue;
        }

        if let Some(&first_b) = trimmed.as_bytes().first()
            && (first_b == b'`' || first_b == b'~')
        {
            let run = trimmed.bytes().take_while(|&b| b == first_b).count();
            if run >= 3 && (first_b == b'~' || !trimmed[run..].contains('`')) {
                in_fence = Some((first_b, run));
                prev_was_blank = false;
                continue;
            }
        }
        if trimmed == "$$" {
            in_math = true;
            prev_was_blank = false;
            continue;
        }

        if trimmed.is_empty() {
            prev_was_blank = true;
            continue;
        }

        if prev_was_blank {
            let first = raw_line.as_bytes().first().copied().unwrap_or(b' ');
            let is_indented = first == b' ' || first == b'\t';
            let is_list_or_ref = trimmed.starts_with("- ")
                || trimmed.starts_with("* ")
                || trimmed.starts_with("+ ")
                || trimmed.starts_with("> ")
                || trimmed.starts_with('[')
                || trimmed
                    .split_once(". ")
                    .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            if !is_indented && !is_list_or_ref {
                last_safe_split = line_start;
            }
        }
        prev_was_blank = false;
    }

    last_safe_split
}

/// Incrementally parses an actively streaming markdown reply by caching the completed
/// top-level prefix as a shared `Arc<[Block]>` and only re-parsing the small active trailing
/// block on each tick (zero prefix deep clones per frame).
fn cached_streaming_blocks_split(md: &str) -> (Arc<[Block]>, Vec<Block>) {
    use std::hash::{Hash, Hasher};

    struct StreamPrefixCache {
        prefix_len: usize,
        prefix_hash: u64,
        blocks: Arc<[Block]>,
    }

    static STREAM_CACHE: Mutex<Option<StreamPrefixCache>> = Mutex::new(None);

    let split = split_stable_markdown_prefix(md);
    if split == 0 {
        return (Arc::from(Vec::new()), parse_blocks(md));
    }
    let prefix = &md[..split];
    let tail = &md[split..];

    let mut h = std::collections::hash_map::DefaultHasher::new();
    prefix.hash(&mut h);
    let prefix_hash = h.finish();

    let prefix_blocks = {
        let guard = lock_recover(&STREAM_CACHE);
        if let Some(cached) = guard.as_ref()
            && cached.prefix_len == split
            && cached.prefix_hash == prefix_hash
        {
            Arc::clone(&cached.blocks)
        } else {
            drop(guard);
            let parsed: Arc<[Block]> = Arc::from(parse_blocks(prefix));
            let mut w = lock_recover(&STREAM_CACHE);
            *w = Some(StreamPrefixCache {
                prefix_len: split,
                prefix_hash,
                blocks: Arc::clone(&parsed),
            });
            parsed
        }
    };

    let tail_blocks = if !tail.trim().is_empty() {
        parse_blocks(tail)
    } else {
        Vec::new()
    };
    (prefix_blocks, tail_blocks)
}

#[cfg(test)]
fn cached_streaming_blocks(md: &str) -> Vec<Block> {
    let (prefix, mut tail) = cached_streaming_blocks_split(md);
    let mut out = prefix.to_vec();
    out.append(&mut tail);
    out
}

fn parse_blocks(md: &str) -> Vec<Block> {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_MATH);
    let parser = Parser::new_ext(md, opts);

    let mut stack: Vec<Container> = vec![Container::Root(Vec::new())];
    let mut bold_depth: usize = 0;
    let mut italic_depth: usize = 0;
    let mut strike_depth: usize = 0;
    let mut link_stack: Vec<String> = Vec::new();

    let current_style = |bold: usize, italic: usize, strike: usize, links: &[String]| InlineStyle {
        bold: bold > 0,
        italic: italic > 0,
        strikethrough: strike > 0,
        code: false,
        math: false,
        link: links.last().cloned(),
    };

    for event in parser {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                stack.push(Container::Heading {
                    level: level as u8,
                    text: RichText::default(),
                });
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(Container::Heading { level, text }) = stack.pop()
                    && !text.is_blank()
                {
                    push_block(&mut stack, Block::Heading(level, text));
                }
            }
            Event::Start(Tag::Paragraph) => {
                stack.push(Container::Paragraph(RichText::default()));
            }
            Event::End(TagEnd::Paragraph) => {
                if let Some(Container::Paragraph(rt)) = stack.pop()
                    && !rt.is_blank()
                {
                    push_block(&mut stack, Block::Paragraph(rt));
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(l) => l.to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                stack.push(Container::CodeBlock {
                    lang,
                    code: String::new(),
                });
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some(Container::CodeBlock { lang, code }) = stack.pop() {
                    push_block(
                        &mut stack,
                        Block::Code {
                            lang,
                            code: code.trim_end_matches('\n').to_string(),
                        },
                    );
                }
            }
            Event::Start(Tag::BlockQuote(_)) => {
                stack.push(Container::Blockquote(Vec::new()));
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                if let Some(Container::Blockquote(blocks)) = stack.pop()
                    && !blocks.is_empty()
                {
                    push_block(&mut stack, Block::Blockquote(blocks));
                }
            }
            Event::Start(Tag::List(first_num)) => {
                stack.push(Container::List {
                    next_order: first_num,
                    items: Vec::new(),
                });
            }
            Event::End(TagEnd::List(_)) => {
                if let Some(Container::List { items, .. }) = stack.pop()
                    && !items.is_empty()
                {
                    push_block(&mut stack, Block::List(items));
                }
            }
            Event::Start(Tag::Item) => {
                let marker = match stack.last_mut() {
                    Some(Container::List {
                        next_order: Some(n),
                        ..
                    }) => {
                        let cur = *n;
                        *n += 1;
                        ListMarker::Ordered(cur)
                    }
                    _ => ListMarker::Bullet,
                };
                stack.push(Container::ListItem {
                    marker,
                    task: None,
                    content: RichText::default(),
                    has_primary_content: false,
                    children: Vec::new(),
                });
            }
            Event::End(TagEnd::Item) => {
                if let Some(Container::ListItem {
                    marker,
                    task,
                    content,
                    children,
                    ..
                }) = stack.pop()
                    && (!content.is_blank() || !children.is_empty())
                    && let Some(Container::List { items, .. }) = stack.last_mut()
                {
                    items.push(ListItem {
                        marker,
                        task,
                        content,
                        children,
                    });
                }
            }
            Event::TaskListMarker(checked) => {
                if let Some(Container::ListItem { task, .. }) = stack.last_mut() {
                    *task = Some(checked);
                }
            }
            Event::Start(Tag::Table(aligns)) => {
                stack.push(Container::Table {
                    alignments: aligns.into_iter().map(TableAlign::from).collect(),
                    headers: Vec::new(),
                    rows: Vec::new(),
                    current_row: Vec::new(),
                });
            }
            Event::Start(Tag::TableHead) | Event::Start(Tag::TableRow) => {
                if let Some(Container::Table { current_row, .. }) = stack.last_mut() {
                    current_row.clear();
                }
            }
            Event::End(TagEnd::TableHead) => {
                if let Some(Container::Table {
                    headers,
                    current_row,
                    ..
                }) = stack.last_mut()
                {
                    *headers = std::mem::take(current_row);
                }
            }
            Event::End(TagEnd::TableRow) => {
                if let Some(Container::Table {
                    rows, current_row, ..
                }) = stack.last_mut()
                {
                    rows.push(std::mem::take(current_row));
                }
            }
            Event::Start(Tag::TableCell) => {
                stack.push(Container::TableCell(RichText::default()));
            }
            Event::End(TagEnd::TableCell) => {
                if let Some(Container::TableCell(rt)) = stack.pop()
                    && let Some(Container::Table { current_row, .. }) = stack.last_mut()
                {
                    current_row.push(rt);
                }
            }
            Event::End(TagEnd::Table) => {
                if let Some(Container::Table {
                    alignments,
                    headers,
                    rows,
                    ..
                }) = stack.pop()
                    && (!headers.is_empty() || !rows.is_empty())
                {
                    push_block(
                        &mut stack,
                        Block::Table {
                            alignments,
                            headers,
                            rows,
                        },
                    );
                }
            }
            Event::Rule => {
                push_block(&mut stack, Block::Rule);
            }
            Event::Start(Tag::Strong) => bold_depth += 1,
            Event::End(TagEnd::Strong) => bold_depth = bold_depth.saturating_sub(1),
            Event::Start(Tag::Emphasis) => italic_depth += 1,
            Event::End(TagEnd::Emphasis) => italic_depth = italic_depth.saturating_sub(1),
            Event::Start(Tag::Strikethrough) => strike_depth += 1,
            Event::End(TagEnd::Strikethrough) => strike_depth = strike_depth.saturating_sub(1),
            Event::Start(Tag::Link { dest_url, .. }) => {
                link_stack.push(dest_url.to_string());
            }
            Event::End(TagEnd::Link) => {
                link_stack.pop();
            }
            Event::Start(Tag::Image { dest_url, .. }) => {
                link_stack.push(dest_url.to_string());
            }
            Event::End(TagEnd::Image) => {
                link_stack.pop();
            }
            Event::Text(t) => {
                let st = current_style(bold_depth, italic_depth, strike_depth, &link_stack);
                if matches!(stack.last(), Some(Container::CodeBlock { .. })) {
                    append_inline(&mut stack, &t, &st);
                } else {
                    let expanded = expand_emoji_shortcodes(&t);
                    append_inline(&mut stack, &expanded, &st);
                }
            }
            Event::Code(c) => {
                let mut st = current_style(bold_depth, italic_depth, strike_depth, &link_stack);
                st.code = true;
                append_inline(&mut stack, &c, &st);
            }
            Event::InlineMath(tex) => {
                let mut st = current_style(bold_depth, italic_depth, strike_depth, &link_stack);
                st.math = true;
                let formatted = format_latex_math(&tex);
                append_inline(&mut stack, &formatted, &st);
            }
            Event::DisplayMath(tex) => {
                let formatted = format_latex_math(&tex);
                let math_block = Block::Math {
                    raw: tex.to_string(),
                    formatted,
                };
                if matches!(stack.last(), Some(Container::Paragraph(_))) {
                    if let Some(Container::Paragraph(rt)) = stack.pop()
                        && !rt.is_blank()
                    {
                        push_block(&mut stack, Block::Paragraph(rt));
                    }
                    push_block(&mut stack, math_block);
                    stack.push(Container::Paragraph(RichText::default()));
                } else {
                    push_block(&mut stack, math_block);
                }
            }
            Event::SoftBreak => {
                let st = current_style(bold_depth, italic_depth, strike_depth, &link_stack);
                if matches!(stack.last(), Some(Container::CodeBlock { .. })) {
                    append_inline(&mut stack, "\n", &st);
                } else {
                    append_inline(&mut stack, " ", &st);
                }
            }
            Event::HardBreak => {
                let st = current_style(bold_depth, italic_depth, strike_depth, &link_stack);
                append_inline(&mut stack, "\n", &st);
            }
            Event::Html(h) | Event::InlineHtml(h) => {
                let st = current_style(bold_depth, italic_depth, strike_depth, &link_stack);
                if matches!(stack.last(), Some(Container::CodeBlock { .. })) {
                    append_inline(&mut stack, &h, &st);
                } else {
                    let trimmed = h.trim().to_ascii_lowercase();
                    if matches!(trimmed.as_str(), "<br>" | "<br/>" | "<br />") {
                        append_inline(&mut stack, "\n", &st);
                    }
                }
            }
            _ => {}
        }
    }

    // Unwind any unclosed containers (defensive for partial streaming chunks)
    while stack.len() > 1 {
        match stack.pop() {
            Some(Container::Paragraph(rt)) if !rt.is_blank() => {
                push_block(&mut stack, Block::Paragraph(rt));
            }
            Some(Container::Heading { level, text }) if !text.is_blank() => {
                push_block(&mut stack, Block::Heading(level, text));
            }
            Some(Container::CodeBlock { lang, code }) => {
                push_block(
                    &mut stack,
                    Block::Code {
                        lang,
                        code: code.trim_end_matches('\n').to_string(),
                    },
                );
            }
            Some(Container::Blockquote(blocks)) if !blocks.is_empty() => {
                push_block(&mut stack, Block::Blockquote(blocks));
            }
            Some(Container::ListItem {
                marker,
                task,
                content,
                children,
                ..
            }) if !content.is_blank() || !children.is_empty() => {
                if let Some(Container::List { items, .. }) = stack.last_mut() {
                    items.push(ListItem {
                        marker,
                        task,
                        content,
                        children,
                    });
                }
            }
            Some(Container::List { items, .. }) if !items.is_empty() => {
                push_block(&mut stack, Block::List(items));
            }
            Some(Container::Table {
                alignments,
                headers,
                rows,
                ..
            }) if !headers.is_empty() || !rows.is_empty() => {
                push_block(
                    &mut stack,
                    Block::Table {
                        alignments,
                        headers,
                        rows,
                    },
                );
            }
            _ => {}
        }
    }

    match stack.pop() {
        Some(Container::Root(blocks)) => blocks,
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_inline_formatting_into_non_overlapping_runs() {
        let md = "Hello **bold** and *italic* and `code` and ~~gone~~ and [link](https://gestu.ca) and ***both***.";
        let blocks = parse_blocks(md);
        assert_eq!(blocks.len(), 1);
        let Block::Paragraph(rt) = &blocks[0] else {
            panic!("expected paragraph, got {:?}", blocks[0]);
        };
        assert_eq!(
            rt.text,
            "Hello bold and italic and code and gone and link and both."
        );
        let mut prev_end = 0;
        for run in &rt.runs {
            assert!(run.range.start >= prev_end);
            assert!(run.range.start < run.range.end);
            assert!(rt.text.is_char_boundary(run.range.start));
            assert!(rt.text.is_char_boundary(run.range.end));
            prev_end = run.range.end;
        }
        assert!(
            rt.runs
                .iter()
                .any(|r| &rt.text[r.range.clone()] == "bold" && r.style.bold)
        );
        assert!(
            rt.runs
                .iter()
                .any(|r| &rt.text[r.range.clone()] == "italic" && r.style.italic)
        );
        assert!(
            rt.runs
                .iter()
                .any(|r| &rt.text[r.range.clone()] == "code" && r.style.code)
        );
        assert!(
            rt.runs
                .iter()
                .any(|r| &rt.text[r.range.clone()] == "gone" && r.style.strikethrough)
        );
        assert!(rt.runs.iter().any(|r| &rt.text[r.range.clone()] == "link"
            && r.style.link.as_deref() == Some("https://gestu.ca")));
        assert!(
            rt.runs
                .iter()
                .any(|r| &rt.text[r.range.clone()] == "both" && r.style.bold && r.style.italic)
        );
    }

    #[test]
    fn parses_ordered_nested_and_task_lists() {
        let md = "\
3. First ordered
   - Nested bullet
     1. Deep ordered
4. Second ordered

- [x] Done task
- [ ] Open task
";
        let blocks = parse_blocks(md);
        assert_eq!(blocks.len(), 2);

        let Block::List(top) = &blocks[0] else {
            panic!("expected first list");
        };
        assert_eq!(top.len(), 2);
        assert_eq!(top[0].marker, ListMarker::Ordered(3));
        assert_eq!(top[0].content.text, "First ordered");
        assert_eq!(top[1].marker, ListMarker::Ordered(4));

        let Block::List(nested) = &top[0].children[0] else {
            panic!("expected nested bullet list");
        };
        assert_eq!(nested[0].marker, ListMarker::Bullet);
        assert_eq!(nested[0].content.text, "Nested bullet");
        let Block::List(deep) = &nested[0].children[0] else {
            panic!("expected deep ordered list");
        };
        assert_eq!(deep[0].marker, ListMarker::Ordered(1));
        assert_eq!(deep[0].content.text, "Deep ordered");

        let Block::List(tasks) = &blocks[1] else {
            panic!("expected task list");
        };
        assert_eq!(tasks[0].task, Some(true));
        assert_eq!(tasks[1].task, Some(false));
    }

    #[test]
    fn parses_markdown_tables_with_alignment_and_inline_styles() {
        let md = "\
| Name | Score | Status |
|:-----|:-----:|-------:|
| **Alpha** | `99` | [ok](https://example.com) |
| Beta | 85 | ~~old~~ |
";
        let blocks = parse_blocks(md);
        assert_eq!(blocks.len(), 1);
        let Block::Table {
            alignments,
            headers,
            rows,
        } = &blocks[0]
        else {
            panic!("expected table, got {:?}", blocks[0]);
        };
        assert_eq!(
            alignments,
            &vec![TableAlign::Left, TableAlign::Center, TableAlign::Right]
        );
        assert_eq!(headers.len(), 3);
        assert_eq!(headers[0].text, "Name");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0].text, "Alpha");
        assert!(rows[0][0].runs[0].style.bold);
        assert_eq!(rows[0][1].text, "99");
        assert!(rows[0][1].runs[0].style.code);
        assert_eq!(
            rows[0][2].runs[0].style.link.as_deref(),
            Some("https://example.com")
        );
        assert!(rows[1][2].runs[0].style.strikethrough);
    }

    #[test]
    fn parses_horizontal_rule_and_fenced_code_blocks() {
        let md = "Intro\n\n---\n\n```rust\nfn main() {}\n```\n";
        let blocks = parse_blocks(md);
        assert_eq!(blocks.len(), 3);
        assert!(matches!(blocks[0], Block::Paragraph(_)));
        assert_eq!(blocks[1], Block::Rule);
        let Block::Code { lang, code } = &blocks[2] else {
            panic!("expected code block");
        };
        assert_eq!(lang, "rust");
        assert_eq!(code, "fn main() {}");
    }

    #[test]
    fn validates_safe_external_urls() {
        assert!(is_safe_external_url("https://gestu.ca/docs"));
        assert!(is_safe_external_url("http://localhost:8080"));
        assert!(is_safe_external_url("mailto:hi@gestu.ca"));
        assert!(!is_safe_external_url("file:///C:/Windows/System32/cmd.exe"));
        assert!(!is_safe_external_url("javascript:alert(1)"));
        assert!(!is_safe_external_url(""));
    }

    #[test]
    fn highlights_rust_json_and_python_tokens_without_overlap() {
        let rust_code = "fn add(x: usize) -> usize { // sum\n    let s = \"hi\";\n    x + 42\n}";
        let spans = highlight_code(rust_code, "rust");
        let mut prev_end = 0;
        for sp in &spans {
            assert!(sp.range.start >= prev_end);
            assert!(sp.range.start < sp.range.end);
            prev_end = sp.range.end;
        }
        assert!(
            spans
                .iter()
                .any(|s| &rust_code[s.range.clone()] == "fn" && s.kind == SyntaxTokenKind::Keyword)
        );
        assert!(
            spans
                .iter()
                .any(|s| rust_code[s.range.clone()].starts_with("//")
                    && s.kind == SyntaxTokenKind::Comment)
        );
        assert!(
            spans
                .iter()
                .any(|s| &rust_code[s.range.clone()] == "\"hi\""
                    && s.kind == SyntaxTokenKind::String)
        );
        assert!(
            spans
                .iter()
                .any(|s| &rust_code[s.range.clone()] == "42" && s.kind == SyntaxTokenKind::Number)
        );

        let json_code = "{\"ok\": true, \"count\": 7}";
        let jspans = highlight_code(json_code, "json");
        assert!(jspans.iter().any(
            |s| &json_code[s.range.clone()] == "\"ok\"" && s.kind == SyntaxTokenKind::TypeOrKey
        ));
        assert!(
            jspans.iter().any(
                |s| &json_code[s.range.clone()] == "true" && s.kind == SyntaxTokenKind::Keyword
            )
        );
    }

    #[test]
    fn formats_inline_and_display_latex_math_and_emojis() {
        assert_eq!(
            format_latex_math(r"x^2 + y_1 = \alpha \cdot \beta"),
            "x² + y₁ = α · β"
        );
        assert_eq!(
            format_latex_math(r"\frac{a + b}{2} \le \sqrt{c}"),
            "(a + b)/2 ≤ √c"
        );
        assert_eq!(format_latex_math(r"x \in \mathbb{R}, \infty"), "x ∈ ℝ, ∞");

        let md = "Ready :rocket: with $E = mc^2$ and :check:\n\n$$\\sum_{i=1}^{n} x_i$$\n";
        let blocks = parse_blocks(md);
        assert!(blocks.len() >= 2);
        let Block::Paragraph(p) = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert!(p.text.contains("🚀"));
        assert!(p.text.contains("✅"));
        assert!(p.text.contains("E = mc²"));
        assert!(p.runs.iter().any(|r| r.style.math));

        assert!(blocks.iter().any(|b| matches!(
            b,
            Block::Math { formatted, .. } if formatted.contains('∑') && formatted.contains("xᵢ")
        )));
    }

    #[test]
    fn incremental_streaming_blocks_match_full_parse() {
        let essay = "# Toronto Architecture\n\nFirst completed paragraph with **bold** and `code`.\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\n## Second Section\n\n- Bullet one\n- Bullet two\n\nTrailing active paragraph still streaming tokens";
        assert!(split_stable_markdown_prefix(essay) > 0);
        assert_eq!(cached_streaming_blocks(essay), parse_blocks(essay));

        // Append more tokens into the trailing paragraph (prefix cache hit)
        let extended = format!("{essay} without reparsing earlier blocks.");
        assert_eq!(
            split_stable_markdown_prefix(essay),
            split_stable_markdown_prefix(&extended)
        );
        assert_eq!(cached_streaming_blocks(&extended), parse_blocks(&extended));

        // Open fenced code block must NOT split inside the fence
        let open_fence = "Intro paragraph.\n\n```python\ndef foo():\n\n    return 1";
        let split = split_stable_markdown_prefix(open_fence);
        assert!(split <= "Intro paragraph.\n\n".len());
        assert_eq!(
            cached_streaming_blocks(open_fence),
            parse_blocks(open_fence)
        );
    }

    #[test]
    fn merge_file_highlights_keeps_ranges_strictly_sorted_and_disjoint() {
        let bold = HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let base = vec![(0..20, bold)];
        let files = vec![5..15, 22..30];
        let color = gpui_kit::hsla(0.5, 0.5, 0.5, 1.0);
        let underline = UnderlineStyle {
            thickness: px(1.0),
            color: Some(color),
            wavy: false,
        };
        let merged = merge_file_highlights(&base, &files, color, underline);
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[0].0, 0..5);
        assert_eq!(merged[1].0, 5..15);
        assert!(merged[1].1.font_weight == Some(FontWeight::BOLD));
        assert!(merged[1].1.underline.is_some());
        assert_eq!(merged[2].0, 15..20);
        assert!(merged[2].1.underline.is_none());
        assert_eq!(merged[3].0, 22..30);
        assert!(merged[3].1.underline.is_some());
        for w in merged.windows(2) {
            assert!(
                w[0].0.end <= w[1].0.start,
                "ranges must be sorted & disjoint"
            );
        }
    }

    #[test]
    fn classifies_ui_fence_aliases_and_auto_detects_finished_blocks() {
        // Explicit fence aliases + trailing tokens
        assert_eq!(classify_ui_fence("gestu-ui"), Some(UiFenceKind::GestuUi));
        assert_eq!(classify_ui_fence("gestu-ui json"), Some(UiFenceKind::GestuUi));
        assert_eq!(classify_ui_fence("gestu-ui,"), Some(UiFenceKind::GestuUi));
        assert_eq!(classify_ui_fence("`gestu_ui`;"), Some(UiFenceKind::GestuUi));
        assert_eq!(classify_ui_fence("  GESTU_UI  "), Some(UiFenceKind::GestuUi));
        assert_eq!(classify_ui_fence("gestuui"), Some(UiFenceKind::GestuUi));
        assert_eq!(classify_ui_fence("interactive-ui"), Some(UiFenceKind::GestuUi));
        assert_eq!(classify_ui_fence("interactive_ui"), Some(UiFenceKind::GestuUi));
        assert_eq!(classify_ui_fence("gestu-widget html"), Some(UiFenceKind::GestuWidget));
        assert_eq!(classify_ui_fence("gestu_widget"), Some(UiFenceKind::GestuWidget));
        assert_eq!(classify_ui_fence("live-widget"), Some(UiFenceKind::GestuWidget));
        assert_eq!(classify_ui_fence("live_widget"), Some(UiFenceKind::GestuWidget));
        assert_eq!(classify_ui_fence("gestu-art svg"), Some(UiFenceKind::GestuArt));
        assert_eq!(classify_ui_fence("gestu_art"), Some(UiFenceKind::GestuArt));
        assert_eq!(classify_ui_fence("json"), None);
        assert_eq!(classify_ui_fence("rust"), None);

        // Finished ```json containing a Gestu-UI card (live trace 12-23 L101)
        let ui_json = r#"{"type":"column","children":[{"type":"card","children":[{"type":"choice","id":"focus","label":"Pick one","options":[{"label":"A","value":"a"}]}]}]}"#;
        assert_eq!(
            detect_unlabeled_ui_block("json", ui_json, true),
            None,
            "must not auto-detect while streaming"
        );
        assert_eq!(
            detect_unlabeled_ui_block("json", ui_json, false),
            Some(UiFenceKind::GestuUi)
        );
        assert_eq!(
            detect_unlabeled_ui_block("", ui_json, false),
            Some(UiFenceKind::GestuUi)
        );

        // Finished ```json containing a widget spec
        let widget_json = r#"{"title":"Loan","inputs":[{"id":"rate","label":"Rate","min":1,"max":10,"value":5}],"outputs":[{"label":"Out","formula":"rate*2"}]}"#;
        assert_eq!(
            detect_unlabeled_ui_block("json", widget_json, false),
            Some(UiFenceKind::GestuWidget)
        );

        // Ordinary JSON & JSON Schema must NOT falsely trigger UI detection
        assert_eq!(
            detect_unlabeled_ui_block("json", r#"{"name":"Alice","age":30}"#, false),
            None
        );
        assert_eq!(
            detect_unlabeled_ui_block("json", r#"{"type":"object","properties":{"id":{"type":"string"}}}"#, false),
            None
        );

        // Finished ```html with Gestu runtime markers -> GestuWidget; ordinary HTML -> None
        assert_eq!(
            detect_unlabeled_ui_block("html", "<div><input data-bind=\"x\"><script>Gestu.state({x:1})</script></div>", false),
            Some(UiFenceKind::GestuWidget)
        );
        assert_eq!(
            detect_unlabeled_ui_block("html", "<button onclick=\"Gestu.send('hi')\">Go</button>", false),
            Some(UiFenceKind::GestuWidget)
        );
        assert_eq!(
            detect_unlabeled_ui_block("html", "<button onclick=\"Gestu.ask('why?')\">Ask</button>", false),
            Some(UiFenceKind::GestuWidget)
        );
        assert_eq!(
            detect_unlabeled_ui_block("html", "<button onclick=\"gestu.ask('why?')\">Ask</button>", false),
            Some(UiFenceKind::GestuWidget)
        );
        assert_eq!(
            detect_unlabeled_ui_block("html", "<div><p>Hello world</p></div>", false),
            None
        );

        // Cross-fence mistake recovery
        assert_eq!(
            resolve_ui_fence("gestu-ui", widget_json, false),
            Some(UiFenceKind::GestuWidget)
        );
        assert_eq!(
            resolve_ui_fence("gestu-widget", ui_json, false),
            Some(UiFenceKind::GestuUi)
        );

        // Finished unparseable card header never stays stuck on "(streaming...)"
        assert_eq!(failed_ui_card_header(true), "UI Card (streaming...)");
        assert_eq!(failed_ui_card_header(false), "UI Card (could not parse)");
        assert!(is_streaming_prefix("streaming"));
        assert!(is_streaming_prefix("side-chat-streaming"));
        assert!(!is_streaming_prefix("msg-42"));
    }

    #[test]
    fn split_stable_markdown_prefix_respects_four_backtick_and_tilde_fences() {
        let open_four = "Intro paragraph.\n\n````markdown\nOuter start\n\n```rust\nfn main() {}\n```\n\nStill inside outer 4-backtick fence";
        let split = split_stable_markdown_prefix(open_four);
        assert!(
            split <= "Intro paragraph.\n\n".len(),
            "4-backtick fence must NOT close on inner triple-backtick fence; split={split}"
        );
        assert_eq!(cached_streaming_blocks(open_four), parse_blocks(open_four));

        let closed_four = "Intro.\n\n````markdown\n```rust\nfn a() {}\n```\n````\n\nAfter paragraph";
        let closed_split = split_stable_markdown_prefix(closed_four);
        assert!(
            closed_split > "Intro.\n\n".len(),
            "closed 4-backtick fence should allow splitting before trailing paragraph"
        );
        assert_eq!(
            cached_streaming_blocks(closed_four),
            parse_blocks(closed_four)
        );

        let open_tilde = "Intro.\n\n~~~~text\n~~~\n\nStill inside 4-tilde fence";
        let t_split = split_stable_markdown_prefix(open_tilde);
        assert!(t_split <= "Intro.\n\n".len());
        assert_eq!(cached_streaming_blocks(open_tilde), parse_blocks(open_tilde));
    }
}
