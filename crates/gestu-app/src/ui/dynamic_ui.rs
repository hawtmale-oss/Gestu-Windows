use crate::turn_runtime::lock_recover;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::StyledImage as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Entity, Focusable as _, FontWeight,
    InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use serde_json::Value;

use crate::icons::{IconName, icon};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{GestuRadius, GestuSemantics, GestuSpacing};

/// Per-card interactive form & toggle state shared across renders.
#[derive(Debug, Default, Clone)]
pub struct CardInteractionState {
    pub values: HashMap<String, String>,
    pub multi_values: HashMap<String, Vec<String>>,
    pub hidden_ids: HashSet<String>,
    /// Node IDs whose initial `"hidden": true` prop has already been seeded once.
    pub seeded_hidden_ids: HashSet<String>,
    pub active_tabs: HashMap<String, usize>,
    pub accordion_open: HashMap<String, bool>,
}

/// Shared store of all `gestu-ui` cards' interactive state across messages.
#[derive(Debug, Default)]
pub struct DynamicUiStore {
    pub cards: HashMap<String, CardInteractionState>,
}

impl DynamicUiStore {
    pub fn card_mut(&mut self, card_key: &str) -> &mut CardInteractionState {
        self.cards.entry(card_key.to_string()).or_default()
    }

    pub fn card(&self, card_key: &str) -> Option<&CardInteractionState> {
        self.cards.get(card_key)
    }

    pub fn collect_form_values(
        &self,
        card_key: &str,
        collect_from: Option<&[String]>,
        live_inputs: &HashMap<String, String>,
    ) -> HashMap<String, String> {
        let mut out = HashMap::new();
        let card = self.cards.get(card_key);
        let prefix = format!("{card_key}:");

        match collect_from {
            Some(ids) if !ids.is_empty() => {
                for id in ids {
                    let input_key = format!("{prefix}{id}");
                    if let Some(v) = live_inputs.get(&input_key) {
                        out.insert(id.clone(), v.clone());
                    } else if let Some(c) = card {
                        if let Some(v) = c.values.get(id) {
                            out.insert(id.clone(), v.clone());
                        } else if let Some(mv) = c.multi_values.get(id) {
                            out.insert(id.clone(), mv.join(", "));
                        }
                    }
                }
            }
            _ => {
                if let Some(c) = card {
                    for (k, v) in &c.values {
                        out.insert(k.clone(), v.clone());
                    }
                    for (k, mv) in &c.multi_values {
                        out.insert(k.clone(), mv.join(", "));
                    }
                }
                for (k, v) in live_inputs {
                    if let Some(field) = k.strip_prefix(&prefix) {
                        out.insert(field.to_string(), v.clone());
                    }
                }
            }
        }
        out
    }
}

pub type UiCallbackFn = Arc<dyn Fn(String, HashMap<String, String>) + Send + Sync + 'static>;

/// Context passed down from `chat.rs` -> `markdown.rs` -> `dynamic_ui.rs`
/// so `gestu-ui` cards can render live GPUI text inputs and submit callbacks.
pub struct DynamicUiContext<'a> {
    pub store: Arc<Mutex<DynamicUiStore>>,
    pub inputs: Arc<Mutex<HashMap<String, Entity<InputState>>>>,
    pub on_callback: UiCallbackFn,
    pub window: &'a mut Window,
    pub cx: &'a mut App,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TextStyleKind {
    Headline,
    Title,
    Body,
    Caption,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ButtonVariantKind {
    Filled,
    Outlined,
    Text,
    Tonal,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AlertSeverityKind {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UiAction {
    Callback {
        event: String,
        data: HashMap<String, String>,
        collect_from: Vec<String>,
    },
    Toggle {
        target_id: String,
    },
    OpenUrl {
        url: String,
    },
    CopyToClipboard {
        text: String,
    },
    LocalReset {
        target_form_ids: Vec<String>,
    },
    /// Evaluates `formula` over the card's field values and writes the result to `target_id`.
    LocalCalc {
        target_id: String,
        formula: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChipSpec {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectOptionSpec {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChoiceOptionSpec {
    pub label: String,
    pub value: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TabSpec {
    pub label: String,
    pub children: Vec<GestuUiNode>,
}

/// Alias exported alongside `GestuUiNode` for diagnostics consumers.
pub type UiNode = GestuUiNode;

/// Structured diagnostics returned by [`parse_ui_with_diagnostics`].
#[derive(Debug, Clone, Default)]
pub struct UiParseDiagnostics {
    pub node: Option<UiNode>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GestuUiNode {
    Column {
        id: Option<String>,
        hidden: bool,
        children: Vec<GestuUiNode>,
    },
    Row {
        id: Option<String>,
        hidden: bool,
        children: Vec<GestuUiNode>,
    },
    Card {
        id: Option<String>,
        hidden: bool,
        title: Option<String>,
        children: Vec<GestuUiNode>,
        action: Option<UiAction>,
    },
    Grid {
        id: Option<String>,
        hidden: bool,
        columns: usize,
        children: Vec<GestuUiNode>,
    },
    Divider {
        id: Option<String>,
        hidden: bool,
    },
    Heading {
        id: Option<String>,
        hidden: bool,
        text: String,
        level: u8,
    },
    Text {
        id: Option<String>,
        hidden: bool,
        value: String,
        style: TextStyleKind,
        bold: bool,
        italic: bool,
        color: Option<String>,
    },
    Badge {
        id: Option<String>,
        hidden: bool,
        value: String,
        color: Option<String>,
    },
    Progress {
        id: Option<String>,
        hidden: bool,
        value: Option<f32>,
        label: Option<String>,
    },
    Stat {
        id: Option<String>,
        hidden: bool,
        value: String,
        label: String,
        description: Option<String>,
    },
    KeyValue {
        id: Option<String>,
        hidden: bool,
        key: String,
        value: String,
    },
    Alert {
        id: Option<String>,
        hidden: bool,
        title: Option<String>,
        message: String,
        severity: AlertSeverityKind,
    },
    Quote {
        id: Option<String>,
        hidden: bool,
        text: String,
        source: Option<String>,
    },
    Code {
        id: Option<String>,
        hidden: bool,
        code: String,
        language: Option<String>,
    },
    List {
        id: Option<String>,
        hidden: bool,
        items: Vec<GestuUiNode>,
        ordered: bool,
    },
    Table {
        id: Option<String>,
        hidden: bool,
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Chart {
        id: Option<String>,
        hidden: bool,
        title: Option<String>,
        chart_type: Option<String>,
        labels: Vec<String>,
        values: Vec<f32>,
        color: Option<String>,
    },
    Button {
        id: Option<String>,
        hidden: bool,
        label: String,
        variant: ButtonVariantKind,
        enabled: bool,
        action: Option<UiAction>,
    },
    TextInput {
        id: String,
        hidden: bool,
        label: Option<String>,
        placeholder: Option<String>,
        value: Option<String>,
    },
    Checkbox {
        id: String,
        hidden: bool,
        label: String,
        checked: bool,
    },
    Switch {
        id: String,
        hidden: bool,
        label: String,
        checked: bool,
    },
    Select {
        id: String,
        hidden: bool,
        label: Option<String>,
        options: Vec<SelectOptionSpec>,
        selected: Option<String>,
    },
    ChipGroup {
        id: String,
        hidden: bool,
        label: Option<String>,
        chips: Vec<ChipSpec>,
        selected: Vec<String>,
        multi: bool,
        selectable: bool,
    },
    Choice {
        id: String,
        hidden: bool,
        label: Option<String>,
        options: Vec<ChoiceOptionSpec>,
        selected: Vec<String>,
        confirm_label: Option<String>,
        action: Option<UiAction>,
    },
    Slider {
        id: String,
        hidden: bool,
        label: Option<String>,
        value: f32,
        min: f32,
        max: f32,
        step: f32,
    },
    Tabs {
        id: Option<String>,
        hidden: bool,
        tabs: Vec<TabSpec>,
        selected_index: usize,
    },
    Accordion {
        id: Option<String>,
        hidden: bool,
        title: String,
        children: Vec<GestuUiNode>,
        expanded: bool,
    },
    /// A drawn illustration (`svg`); generated-image prompts and URLs show their caption only.
    Image {
        id: Option<String>,
        hidden: bool,
        svg: Option<String>,
        alt: Option<String>,
        height: Option<f32>,
    },
    /// A named glyph (mapped to an emoji) or an emoji itself.
    Icon {
        id: Option<String>,
        hidden: bool,
        name: String,
        size: f32,
        color: Option<String>,
    },
    /// A circle with the person's initials.
    Avatar {
        id: Option<String>,
        hidden: bool,
        name: String,
        size: f32,
    },
    /// A timer counting down from when the card first appeared; fires its action at zero.
    Countdown {
        id: Option<String>,
        hidden: bool,
        seconds: u64,
        label: Option<String>,
        action: Option<UiAction>,
    },
}

impl GestuUiNode {
    pub fn node_id(&self) -> Option<&str> {
        match self {
            GestuUiNode::Column { id, .. }
            | GestuUiNode::Row { id, .. }
            | GestuUiNode::Card { id, .. }
            | GestuUiNode::Grid { id, .. }
            | GestuUiNode::Divider { id, .. }
            | GestuUiNode::Heading { id, .. }
            | GestuUiNode::Text { id, .. }
            | GestuUiNode::Badge { id, .. }
            | GestuUiNode::Progress { id, .. }
            | GestuUiNode::Stat { id, .. }
            | GestuUiNode::KeyValue { id, .. }
            | GestuUiNode::Alert { id, .. }
            | GestuUiNode::Quote { id, .. }
            | GestuUiNode::Code { id, .. }
            | GestuUiNode::List { id, .. }
            | GestuUiNode::Table { id, .. }
            | GestuUiNode::Chart { id, .. }
            | GestuUiNode::Button { id, .. }
            | GestuUiNode::Tabs { id, .. }
            | GestuUiNode::Accordion { id, .. }
            | GestuUiNode::Image { id, .. }
            | GestuUiNode::Icon { id, .. }
            | GestuUiNode::Avatar { id, .. }
            | GestuUiNode::Countdown { id, .. } => id.as_deref(),
            GestuUiNode::TextInput { id, .. }
            | GestuUiNode::Checkbox { id, .. }
            | GestuUiNode::Switch { id, .. }
            | GestuUiNode::Select { id, .. }
            | GestuUiNode::ChipGroup { id, .. }
            | GestuUiNode::Choice { id, .. }
            | GestuUiNode::Slider { id, .. } => Some(id.as_str()),
        }
    }

    pub fn is_initially_hidden(&self) -> bool {
        match self {
            GestuUiNode::Column { hidden, .. }
            | GestuUiNode::Row { hidden, .. }
            | GestuUiNode::Card { hidden, .. }
            | GestuUiNode::Grid { hidden, .. }
            | GestuUiNode::Divider { hidden, .. }
            | GestuUiNode::Heading { hidden, .. }
            | GestuUiNode::Text { hidden, .. }
            | GestuUiNode::Badge { hidden, .. }
            | GestuUiNode::Progress { hidden, .. }
            | GestuUiNode::Stat { hidden, .. }
            | GestuUiNode::KeyValue { hidden, .. }
            | GestuUiNode::Alert { hidden, .. }
            | GestuUiNode::Quote { hidden, .. }
            | GestuUiNode::Code { hidden, .. }
            | GestuUiNode::List { hidden, .. }
            | GestuUiNode::Table { hidden, .. }
            | GestuUiNode::Chart { hidden, .. }
            | GestuUiNode::Button { hidden, .. }
            | GestuUiNode::TextInput { hidden, .. }
            | GestuUiNode::Checkbox { hidden, .. }
            | GestuUiNode::Switch { hidden, .. }
            | GestuUiNode::Select { hidden, .. }
            | GestuUiNode::ChipGroup { hidden, .. }
            | GestuUiNode::Choice { hidden, .. }
            | GestuUiNode::Slider { hidden, .. }
            | GestuUiNode::Tabs { hidden, .. }
            | GestuUiNode::Accordion { hidden, .. }
            | GestuUiNode::Image { hidden, .. }
            | GestuUiNode::Icon { hidden, .. }
            | GestuUiNode::Avatar { hidden, .. }
            | GestuUiNode::Countdown { hidden, .. } => *hidden,
        }
    }
}

/// Seeds initial default values and initial `"hidden": true` flags for every control in `node`
/// into `store` via `entry().or_insert()`, so `local_calc`, `Callback`, and `Toggle` actions
/// always see initial defaults even before the user interacts with every control.
pub fn seed_card_defaults(node: &GestuUiNode, store: &mut DynamicUiStore, card_key: &str) {
    let card = store.card_mut(card_key);
    seed_node_defaults(node, card);
}

fn seed_node_defaults(node: &GestuUiNode, card: &mut CardInteractionState) {
    if node.is_initially_hidden()
        && let Some(nid) = node.node_id()
        && !nid.is_empty()
        && card.seeded_hidden_ids.insert(nid.to_string())
    {
        card.hidden_ids.insert(nid.to_string());
    }
    match node {
        GestuUiNode::Column { children, .. }
        | GestuUiNode::Row { children, .. }
        | GestuUiNode::Card { children, .. }
        | GestuUiNode::Grid { children, .. }
        | GestuUiNode::Accordion { children, .. } => {
            for ch in children {
                seed_node_defaults(ch, card);
            }
        }
        GestuUiNode::List { items, .. } => {
            for ch in items {
                seed_node_defaults(ch, card);
            }
        }
        GestuUiNode::Tabs { tabs, .. } => {
            for tab in tabs {
                for ch in &tab.children {
                    seed_node_defaults(ch, card);
                }
            }
        }
        GestuUiNode::Slider { id, value, .. } => {
            if !id.is_empty() {
                card.values
                    .entry(id.clone())
                    .or_insert_with(|| format_calc(*value as f64));
            }
        }
        GestuUiNode::Checkbox { id, checked, .. } | GestuUiNode::Switch { id, checked, .. } => {
            if !id.is_empty() {
                card.values
                    .entry(id.clone())
                    .or_insert_with(|| checked.to_string());
            }
        }
        GestuUiNode::Select {
            id,
            options,
            selected,
            ..
        } => {
            if !id.is_empty()
                && let Some(sel) = selected
            {
                let resolved = options
                    .iter()
                    .find(|o| o.value == *sel || o.label == *sel)
                    .map(|o| o.value.clone())
                    .unwrap_or_else(|| sel.clone());
                card.values.entry(id.clone()).or_insert(resolved);
            }
        }
        GestuUiNode::ChipGroup {
            id,
            selected,
            multi,
            ..
        } => {
            if !id.is_empty() && !selected.is_empty() {
                if *multi {
                    card.multi_values
                        .entry(id.clone())
                        .or_insert_with(|| selected.clone());
                } else {
                    card.values
                        .entry(id.clone())
                        .or_insert_with(|| selected[0].clone());
                }
            }
        }
        GestuUiNode::Choice { id, selected, .. } => {
            if !id.is_empty() {
                card.multi_values
                    .entry(id.clone())
                    .or_insert_with(|| selected.clone());
            }
        }
        GestuUiNode::TextInput { id, value, .. } => {
            if !id.is_empty()
                && let Some(v) = value
            {
                card.values.entry(id.clone()).or_insert_with(|| v.clone());
            }
        }
        _ => {}
    }
}

/// Resolves the action fired when a `Choice` node's Confirm button is clicked:
/// - Defaults to event `"choice_confirm"` with `id` included in payload data & `collect_from`.
/// - When a custom `Callback` action provides a non-empty `collect_from` list, automatically
///   includes the `Choice`'s own `id` so its selected option is never dropped.
pub fn resolve_choice_action(id: &str, action: Option<&UiAction>) -> UiAction {
    match action {
        None => {
            let mut data = HashMap::new();
            let mut collect_from = Vec::new();
            if !id.is_empty() {
                data.insert("id".to_string(), id.to_string());
                collect_from.push(id.to_string());
            }
            UiAction::Callback {
                event: "choice_confirm".to_string(),
                data,
                collect_from,
            }
        }
        Some(UiAction::Callback {
            event,
            data,
            collect_from,
        }) => {
            let mut resolved_event = event.trim().to_string();
            if resolved_event.is_empty() {
                resolved_event = "choice_confirm".to_string();
            }
            let mut resolved_collect = collect_from.clone();
            if !resolved_collect.is_empty()
                && !id.is_empty()
                && !resolved_collect.iter().any(|f| f == id)
            {
                resolved_collect.push(id.to_string());
            }
            UiAction::Callback {
                event: resolved_event,
                data: data.clone(),
                collect_from: resolved_collect,
            }
        }
        Some(other) => other.clone(),
    }
}

/// Parse a `gestu-ui` fenced JSON body into a `GestuUiNode` tree.
/// Supports a single JSON object, root arrays, wrapper objects (`components`/`children`/`ui`/`card`),
/// NDJSON (one object per line), and lenient JSON repair for minor LLM typos.
/// Returns `None` if JSON is incomplete or describes no recognized UI component.
pub fn parse_gestu_ui(raw: &str) -> Option<GestuUiNode> {
    parse_ui_with_diagnostics(raw).node
}

/// Like [`parse_ui_with_diagnostics`], but avoids auto-closing unclosed EOF brackets so
/// mid-stream cards do not flicker into half-built trees before their closing tokens arrive.
pub fn parse_ui_with_diagnostics_streaming(raw: &str) -> UiParseDiagnostics {
    parse_ui_with_diagnostics_inner(raw, false)
}

/// Parses a `gestu-ui` JSON body with structured diagnostics (`node`, `warnings`, `error`).
pub fn parse_ui_with_diagnostics(raw: &str) -> UiParseDiagnostics {
    parse_ui_with_diagnostics_inner(raw, true)
}

/// Parses `raw` into a JSON [`Value`], using strict `serde_json::from_str` as the fast path and
/// falling back to [`repair_llm_json`] on error. Used by `markdown.rs` for unlabeled JSON detection.
pub(crate) fn parse_repaired_json_value(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return Some(val);
    }
    let repaired = repair_llm_json(trimmed);
    serde_json::from_str::<Value>(&repaired).ok()
}

fn concise_serde_error(err: &serde_json::Error) -> String {
    let msg = err.to_string();
    let short = msg
        .split(" at line ")
        .next()
        .unwrap_or(&msg)
        .trim()
        .to_string();
    format!("JSON syntax error (line {}, col {}): {short}", err.line(), err.column())
}

fn parse_ui_with_diagnostics_inner(raw: &str, allow_eof_close: bool) -> UiParseDiagnostics {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return UiParseDiagnostics {
            node: None,
            warnings: Vec::new(),
            error: Some("Empty UI block".to_string()),
        };
    }

    let unwrapped = strip_wrapping_markdown_fence(trimmed);
    let body = unwrapped.trim();
    if body.is_empty() {
        return UiParseDiagnostics {
            node: None,
            warnings: Vec::new(),
            error: Some("Empty UI block".to_string()),
        };
    }

    let mut warnings = Vec::new();

    // NDJSON support: multiple lines each starting with '{'
    let lines: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() > 1 && lines.iter().all(|l| l.starts_with('{')) {
        let mut children = Vec::new();
        for line in &lines {
            let val = serde_json::from_str::<Value>(line).ok().or_else(|| {
                let rep = repair_llm_json_inner(line, allow_eof_close);
                serde_json::from_str::<Value>(&rep).ok()
            });
            if let Some(v) = val
                && let Some(node) = parse_root_value(&v, &mut warnings)
            {
                children.push(node);
            }
        }
        if !children.is_empty() {
            return UiParseDiagnostics {
                node: Some(GestuUiNode::Column {
                    id: None,
                    hidden: false,
                    children,
                }),
                warnings,
                error: None,
            };
        }
    }

    // Fast path: strict JSON parse
    let val = match serde_json::from_str::<Value>(body) {
        Ok(v) => v,
        Err(strict_err) => {
            let repaired = repair_llm_json_inner(body, allow_eof_close);
            match serde_json::from_str::<Value>(&repaired) {
                Ok(v) => v,
                Err(_) => {
                    return UiParseDiagnostics {
                        node: None,
                        warnings,
                        error: Some(concise_serde_error(&strict_err)),
                    };
                }
            }
        }
    };

    match parse_root_value(&val, &mut warnings) {
        Some(node) => UiParseDiagnostics {
            node: Some(node),
            warnings,
            error: None,
        },
        None => UiParseDiagnostics {
            node: None,
            warnings,
            error: Some("JSON does not describe a recognized Gestu-UI component".to_string()),
        },
    }
}

/// Repairs common LLM JSON formatting glitches (wrapping markdown fences, smart/curly quotes,
/// `//` & `/* */` comments, literal newlines/tabs in strings, `"key"=[` typos, stray duplicate or
/// single-quoted keys like `" "'label'":`, trailing commas, extra trailing `]}`, mismatched `}`
/// before missing `]`, and missing outer `]`/`}` at EOF after closed structures).
pub fn repair_llm_json(raw: &str) -> String {
    repair_llm_json_inner(raw, true)
}

fn repair_llm_json_inner(raw: &str, allow_eof_close: bool) -> String {
    let stripped = strip_wrapping_markdown_fence(raw.trim());
    let pass1 = normalize_curly_quotes(stripped);
    let pass2 = fix_keys_and_single_quoted_strings(&pass1);
    let pass3 = strip_comments_and_escape_string_controls(&pass2);
    let pass4 = balance_brackets(&pass3, allow_eof_close);
    strip_trailing_commas(&pass4)
}

/// Strips a single outer markdown code fence (` ```json ` / ` ~~~ `) if nested inside a UI block.
fn strip_wrapping_markdown_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some(first_ch) = trimmed.chars().next() else {
        return trimmed;
    };
    if first_ch != '`' && first_ch != '~' {
        return trimmed;
    }
    let fence_len = trimmed.chars().take_while(|&c| c == first_ch).count();
    if fence_len < 3 {
        return trimmed;
    }
    let Some(first_nl) = trimmed.find('\n') else {
        return trimmed;
    };
    let mut inner = &trimmed[first_nl + 1..];
    inner = inner.trim_end_matches([' ', '\t', '\r', '\n']);
    if let Some(last_nl) = inner.rfind('\n') {
        let last_line = inner[last_nl + 1..].trim();
        if last_line.len() >= fence_len && last_line.chars().all(|c| c == first_ch) {
            return inner[..last_nl].trim();
        }
    } else if inner.len() >= fence_len && inner.chars().all(|c| c == first_ch) {
        return "";
    }
    inner.trim()
}

/// Normalizes smart/curly delimiter quotes (`“`/`”` -> `"`, `‘`/`’` -> `'`) outside ASCII
/// strings while preserving curly quotes used as prose punctuation inside ASCII `"..."` strings.
fn normalize_curly_quotes(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut in_ascii_str = false;
    let mut in_curly_str = false;
    let mut escaped = false;

    for ch in src.chars() {
        if in_ascii_str {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' || ch == '\n' {
                in_ascii_str = false;
            }
            continue;
        }
        if in_curly_str {
            if escaped {
                out.push(ch);
                escaped = false;
            } else if ch == '\\' {
                out.push(ch);
                escaped = true;
            } else if ch == '\u{201D}' || ch == '"' {
                out.push('"');
                in_curly_str = false;
            } else {
                out.push(ch);
            }
            continue;
        }
        match ch {
            '"' => {
                out.push('"');
                in_ascii_str = true;
            }
            '\u{201C}' | '\u{201D}' => {
                out.push('"');
                in_curly_str = true;
            }
            '\u{2018}' | '\u{2019}' => out.push('\''),
            other => out.push(other),
        }
    }
    out
}

fn strip_comments_and_escape_string_controls(src: &str) -> String {
    let mut out = String::with_capacity(src.len() + 16);
    let mut chars = src.chars().peekable();
    let mut in_str = false;
    let mut escaped = false;

    while let Some(ch) = chars.next() {
        if in_str {
            if escaped {
                out.push(ch);
                escaped = false;
                continue;
            }
            match ch {
                '\\' => {
                    out.push('\\');
                    escaped = true;
                }
                '"' => {
                    out.push('"');
                    in_str = false;
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                        out.push_str("\\n");
                    } else {
                        out.push_str("\\r");
                    }
                }
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => {
                    out.push_str(&format!("\\u{:04x}", c as u32));
                }
                other => out.push(other),
            }
            continue;
        }

        // Outside strings: strip // line comments and /* ... */ block comments
        if ch == '/' {
            if chars.peek() == Some(&'/') {
                chars.next();
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
                continue;
            }
            if chars.peek() == Some(&'*') {
                chars.next();
                let mut prev = '\0';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
                continue;
            }
        }

        if ch == '"' {
            out.push('"');
            in_str = true;
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_normal_json_key(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    if bytes.first() != Some(&b'"') {
        return false;
    }
    let mut i = 1;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\n' || b == b'\r' {
            return false;
        }
        if b == b'"' {
            let inner = &rest[1..i];
            if inner.is_empty() || (inner.starts_with('\'') && inner.ends_with('\'') && inner.len() >= 2) {
                return false;
            }
            let mut j = i + 1;
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                j += 1;
            }
            return bytes.get(j) == Some(&b':');
        }
        i += 1;
    }
    false
}

/// Repairs malformed object keys before `:` such as:
/// - `" "'label'":` (live trace 12-23 L104)
/// - `""label":` / `" "label":`
/// - `"'label'":`
/// - `'label':`
/// Returns `Some((clean_key, bytes_consumed_up_to_colon))`.
fn try_repair_object_key(rest: &str) -> Option<(String, usize)> {
    if is_normal_json_key(rest) {
        return None;
    }
    let bytes = rest.as_bytes();

    // Helper: check that `pos` skips optional spaces/tabs and lands on ':'
    let check_colon = |mut pos: usize| -> Option<usize> {
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
            pos += 1;
        }
        (bytes.get(pos) == Some(&b':')).then_some(pos)
    };

    // Pattern A: stray empty/whitespace double-quoted prefix (`" "` or `""`) before real key + `:`
    if bytes.first() == Some(&b'"') {
        let mut p = 1;
        while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        if bytes.get(p) == Some(&b'"') {
            p += 1;
            while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
                p += 1;
            }
            if let Some(&q) = bytes.get(p) {
                if q == b'\'' || q == b'"' {
                    let start = p + 1;
                    let mut end = start;
                    while end < bytes.len() && bytes[end] != q && bytes[end] != b'\n' && bytes[end] != b'\r' {
                        end += 1;
                    }
                    if end > start && bytes.get(end) == Some(&q) {
                        let key = &rest[start..end];
                        let mut after = end + 1;
                        while bytes.get(after) == Some(&b'"') {
                            after += 1;
                        }
                        if let Some(colon_pos) = check_colon(after) {
                            return Some((key.to_string(), colon_pos));
                        }
                    }
                } else if q.is_ascii_alphabetic() || q == b'_' {
                    let start = p;
                    let mut end = start;
                    while end < bytes.len()
                        && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'-')
                    {
                        end += 1;
                    }
                    let key = &rest[start..end];
                    let mut after = end;
                    while bytes.get(after) == Some(&b'"') {
                        after += 1;
                    }
                    if !key.is_empty()
                        && let Some(colon_pos) = check_colon(after)
                    {
                        return Some((key.to_string(), colon_pos));
                    }
                }
            }
        }
    }

    // Pattern B: `"'label'":`
    if rest.starts_with("\"'") {
        let start = 2;
        if let Some(rel_end) = rest[start..].find('\'') {
            let end = start + rel_end;
            let key = &rest[start..end];
            if !key.is_empty() && !key.contains('\n') && !key.contains('\r') {
                let mut after = end + 1;
                if bytes.get(after) == Some(&b'"') {
                    after += 1;
                }
                if let Some(colon_pos) = check_colon(after) {
                    return Some((key.to_string(), colon_pos));
                }
            }
        }
    }

    // Pattern C: `'label':`
    if bytes.first() == Some(&b'\'') {
        let start = 1;
        let mut end = start;
        while end < bytes.len() && bytes[end] != b'\'' && bytes[end] != b'\n' && bytes[end] != b'\r' {
            end += 1;
        }
        if end > start && bytes.get(end) == Some(&b'\'') {
            let key = &rest[start..end];
            if let Some(colon_pos) = check_colon(end + 1) {
                return Some((key.to_string(), colon_pos));
            }
        }
    }

    None
}

fn try_repair_single_quoted_value(rest: &str) -> Option<(String, usize)> {
    let bytes = rest.as_bytes();
    if bytes.first() != Some(&b'\'') {
        return None;
    }
    let mut i = 1;
    let mut inner = String::new();
    while i < bytes.len() {
        let ch = rest[i..].chars().next()?;
        if ch == '\n' || ch == '\r' {
            return None;
        }
        if ch == '\\' {
            i += 1;
            let next = rest[i..].chars().next()?;
            match next {
                '\'' => inner.push('\''),
                '\\' => inner.push('\\'),
                'n' => inner.push('\n'),
                't' => inner.push('\t'),
                'r' => inner.push('\r'),
                other => {
                    inner.push('\\');
                    inner.push(other);
                }
            }
            i += next.len_utf8();
            continue;
        }
        if ch == '\'' {
            let end_pos = i + 1;
            let mut peek = end_pos;
            while peek < bytes.len() && bytes[peek].is_ascii_whitespace() {
                peek += 1;
            }
            if peek >= bytes.len() || matches!(bytes[peek], b',' | b'}' | b']') {
                return Some((inner, end_pos));
            }
            return None;
        }
        inner.push(ch);
        i += ch.len_utf8();
    }
    None
}

fn fix_keys_and_single_quoted_strings(src: &str) -> String {
    let mut out = String::with_capacity(src.len() + 16);
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    let mut escaped = false;
    let mut stack: Vec<u8> = Vec::new();
    let mut prev_sig: u8 = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
                prev_sig = b'"';
            }
            i += ch.len_utf8();
            continue;
        }

        // Skip // and /* */ comments outside strings without disturbing prev_sig
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                let ch = src[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            out.push_str("/*");
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    out.push_str("*/");
                    i += 2;
                    break;
                }
                let ch = src[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }

        // Fix LLM typo `"children=[` or `"key"={` -> `"children":[`
        if prev_sig == b'"' && b == b'=' {
            let mut peek = i + 1;
            while peek < bytes.len() && bytes[peek].is_ascii_whitespace() {
                peek += 1;
            }
            if let Some(&nb) = bytes.get(peek)
                && (matches!(nb, b'[' | b'{' | b'"' | b'\'' | b'-' | b't' | b'f' | b'n')
                    || nb.is_ascii_digit())
            {
                out.push(':');
                prev_sig = b':';
                i += 1;
                continue;
            }
        }

        // Repair malformed object keys at key position (`{` or `,` inside `{ ... }`)
        if stack.last() == Some(&b'{')
            && matches!(prev_sig, b'{' | b',')
            && (b == b'"' || b == b'\'')
            && let Some((key, consumed)) = try_repair_object_key(&src[i..])
            && let Ok(encoded) = serde_json::to_string(&key)
        {
            out.push_str(&encoded);
            prev_sig = b'"';
            i += consumed;
            continue;
        }

        // Repair single-quoted JSON string values
        if b == b'\''
            && (prev_sig == b':'
                || (stack.last() == Some(&b'[') && matches!(prev_sig, b'[' | b',')))
            && let Some((val, consumed)) = try_repair_single_quoted_value(&src[i..])
            && let Ok(encoded) = serde_json::to_string(&val)
        {
            out.push_str(&encoded);
            prev_sig = b'"';
            i += consumed;
            continue;
        }

        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        if b == b'"' {
            in_str = true;
        } else if b == b'{' || b == b'[' {
            stack.push(b);
            prev_sig = b;
        } else if b == b'}' || b == b']' {
            let want = if b == b'}' { b'{' } else { b'[' };
            if stack.last() == Some(&want) {
                stack.pop();
            } else if let Some(pos) = stack.iter().rposition(|&x| x == want) {
                stack.truncate(pos);
            }
            prev_sig = b;
        } else if !b.is_ascii_whitespace() {
            prev_sig = b;
        }
        i += ch.len_utf8();
    }
    out
}

fn balance_brackets(src: &str, allow_eof_close: bool) -> String {
    let mut out = String::with_capacity(src.len() + 16);
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    let mut escaped = false;
    let mut stack: Vec<u8> = Vec::new();
    let mut seen_root = false;
    let mut root_closed = false;
    let mut last_non_ws: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        let ch = src[i..].chars().next().unwrap();
        i += ch.len_utf8();

        if in_str {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
                last_non_ws = Some(b'"');
            }
            continue;
        }

        if b == b'"' {
            in_str = true;
            out.push('"');
            last_non_ws = Some(b'"');
            continue;
        }

        if root_closed {
            // Drop extra trailing `]` or `}` after root has closed (e.g. live trace 12-15 L116 `...}]}]}]}`).
            if b == b'}' || b == b']' {
                continue;
            }
            out.push(ch);
            if !ch.is_whitespace() {
                last_non_ws = Some(b);
            }
            continue;
        }

        if b == b'{' || b == b'[' {
            seen_root = true;
            stack.push(b);
            out.push(ch);
            last_non_ws = Some(b);
            continue;
        }

        if b == b'}' || b == b']' {
            let want = if b == b'}' { b'{' } else { b'[' };
            if stack.last() == Some(&want) {
                stack.pop();
                out.push(ch);
                last_non_ws = Some(b);
                if stack.is_empty() && seen_root {
                    root_closed = true;
                }
            } else if let Some(pos) = stack.iter().rposition(|&x| x == want) {
                // Missing inner closer(s) before an outer closer (e.g. live trace 12-23 L96 missing `]` before `}`).
                while stack.len() > pos + 1 {
                    let unclosed = stack.pop().unwrap();
                    let closer = if unclosed == b'{' { '}' } else { ']' };
                    out.push(closer);
                }
                stack.pop();
                out.push(ch);
                last_non_ws = Some(b);
                if stack.is_empty() && seen_root {
                    root_closed = true;
                }
            }
            // Otherwise: stray closer with no matching opener -> drop it.
            continue;
        }

        out.push(ch);
        if !ch.is_whitespace() {
            last_non_ws = Some(b);
        }
    }

    // Only auto-close unclosed outer containers at EOF when explicitly allowed (finished block)
    // and at least the innermost object/array finished cleanly (`}` or `]`), avoiding premature
    // acceptance of half-streamed JSON like `{"type":"card","children":[{"type":"text"`.
    if allow_eof_close
        && !in_str
        && !stack.is_empty()
        && matches!(last_non_ws, Some(b'}' | b']'))
    {
        while let Some(open) = stack.pop() {
            out.push(if open == b'{' { '}' } else { ']' });
        }
    }

    out
}

fn strip_trailing_commas(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    let mut escaped = false;

    while i < bytes.len() {
        let b = bytes[i];
        let ch = src[i..].chars().next().unwrap();
        if in_str {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += ch.len_utf8();
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
            continue;
        }
        if b == b',' {
            let mut peek = i + 1;
            while peek < bytes.len() && bytes[peek].is_ascii_whitespace() {
                peek += 1;
            }
            if peek < bytes.len() && matches!(bytes[peek], b'}' | b']') {
                i += 1;
                continue;
            }
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn json_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let cleaned = s
                .trim()
                .trim_start_matches('$')
                .trim_end_matches('%')
                .replace(',', "");
            cleaned.trim().parse::<f64>().ok().filter(|f| f.is_finite())
        }
        _ => None,
    }
}

fn json_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.round() as i64)),
        Value::String(_) => json_f64(v).map(|f| f.round() as i64),
        _ => None,
    }
}

fn json_usize(v: &Value) -> Option<usize> {
    json_i64(v).and_then(|n| (n >= 0).then_some(n as usize))
}

fn json_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n
            .as_i64()
            .map(|i| i != 0)
            .or_else(|| n.as_f64().map(|f| f != 0.0)),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" | "on" => Some(true),
            "false" | "no" | "0" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn parse_string_or_array(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(arr)) => arr
            .iter()
            .map(string_coerced)
            .filter(|s| !s.is_empty())
            .collect(),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Vec::new()
            } else {
                vec![trimmed.to_string()]
            }
        }
        Some(other) if !other.is_null() => {
            let s = string_coerced(other);
            if s.is_empty() { Vec::new() } else { vec![s] }
        }
        _ => Vec::new(),
    }
}

fn str_field<'a>(obj: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(v) = obj.get(*k)
            && let Some(s) = v.as_str()
        {
            return Some(s);
        }
    }
    None
}

fn string_coerced(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn string_field_coerced(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(v) = obj.get(*k)
            && !v.is_null()
        {
            return Some(string_coerced(v));
        }
    }
    None
}

fn parse_root_value(val: &Value, warnings: &mut Vec<String>) -> Option<GestuUiNode> {
    match val {
        Value::Array(arr) => {
            let children: Vec<GestuUiNode> = arr
                .iter()
                .filter_map(|item| parse_child_value(item, warnings))
                .collect();
            if children.is_empty() {
                None
            } else {
                Some(GestuUiNode::Column {
                    id: None,
                    hidden: false,
                    children,
                })
            }
        }
        Value::Object(obj) => {
            if str_field(obj, &["type", "component", "kind", "node"]).is_some() {
                return parse_node_with_warnings(val, warnings);
            }
            // Wrapper objects: {"ui": {...}}, {"card": {...}}, {"root": {...}}, {"layout": {...}}
            for wrapper_key in ["ui", "card", "root", "layout"] {
                if let Some(inner) = obj.get(wrapper_key) {
                    if let Some(node) = parse_root_value(inner, warnings) {
                        return Some(node);
                    }
                    if wrapper_key == "card"
                        && let Some(card_obj) = inner.as_object()
                    {
                        let children =
                            parse_children_any(card_obj, &["children", "components", "items"], warnings);
                        if !children.is_empty() || str_field(card_obj, &["title"]).is_some() {
                            return Some(GestuUiNode::Card {
                                id: str_field(card_obj, &["id"]).map(str::to_string),
                                hidden: card_obj
                                    .get("hidden")
                                    .and_then(json_bool)
                                    .unwrap_or(false),
                                title: str_field(card_obj, &["title"]).map(str::to_string),
                                children,
                                action: parse_action(card_obj.get("action")),
                            });
                        }
                    }
                }
            }
            // Array wrapper objects: {"components": [...]}, {"children": [...]}, {"elements": [...]}
            for list_key in ["components", "children", "elements"] {
                if let Some(arr) = obj.get(list_key).and_then(Value::as_array) {
                    let children: Vec<GestuUiNode> = arr
                        .iter()
                        .filter_map(|item| parse_child_value(item, warnings))
                        .collect();
                    if !children.is_empty() {
                        let id = str_field(obj, &["id"]).map(str::to_string);
                        let hidden = obj.get("hidden").and_then(json_bool).unwrap_or(false);
                        if let Some(title) = str_field(obj, &["title"]).map(str::to_string) {
                            return Some(GestuUiNode::Card {
                                id,
                                hidden,
                                title: Some(title),
                                children,
                                action: parse_action(obj.get("action")),
                            });
                        }
                        return Some(GestuUiNode::Column {
                            id,
                            hidden,
                            children,
                        });
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn parse_child_value(v: &Value, warnings: &mut Vec<String>) -> Option<GestuUiNode> {
    if let Some(s) = v.as_str() {
        Some(GestuUiNode::Text {
            id: None,
            hidden: false,
            value: s.to_string(),
            style: TextStyleKind::Body,
            bold: false,
            italic: false,
            color: None,
        })
    } else if let Some(obj) = v.as_object() {
        if str_field(obj, &["type", "component", "kind", "node"]).is_some() {
            parse_node_with_warnings(v, warnings)
        } else {
            parse_root_value(v, warnings)
        }
    } else {
        None
    }
}

fn parse_children_any(
    obj: &serde_json::Map<String, Value>,
    keys: &[&str],
    warnings: &mut Vec<String>,
) -> Vec<GestuUiNode> {
    for key in keys {
        if let Some(arr) = obj.get(*key).and_then(Value::as_array) {
            return arr
                .iter()
                .filter_map(|v| parse_child_value(v, warnings))
                .collect();
        }
    }
    Vec::new()
}

fn parse_list_items(
    obj: &serde_json::Map<String, Value>,
    warnings: &mut Vec<String>,
) -> Vec<GestuUiNode> {
    let Some(arr) = obj
        .get("items")
        .or_else(|| obj.get("children"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| {
            if let Some(s) = v.as_str() {
                Some(GestuUiNode::Text {
                    id: None,
                    hidden: false,
                    value: s.to_string(),
                    style: TextStyleKind::Body,
                    bold: false,
                    italic: false,
                    color: None,
                })
            } else if let Some(co) = v.as_object() {
                if str_field(co, &["type", "component", "kind", "node"]).is_some() {
                    parse_node_with_warnings(v, warnings)
                } else {
                    let primary = string_field_coerced(co, &["text", "value", "label", "title"])?;
                    if primary.is_empty() {
                        return None;
                    }
                    let extra = str_field(co, &["description", "detail", "subtitle"])
                        .filter(|d| !d.is_empty() && *d != primary.as_str());
                    let combined = match extra {
                        Some(d) => format!("{primary} — {d}"),
                        None => primary,
                    };
                    Some(GestuUiNode::Text {
                        id: str_field(co, &["id"]).map(str::to_string),
                        hidden: co.get("hidden").and_then(json_bool).unwrap_or(false),
                        value: combined,
                        style: TextStyleKind::Body,
                        bold: co.get("bold").and_then(json_bool).unwrap_or(false),
                        italic: co.get("italic").and_then(json_bool).unwrap_or(false),
                        color: str_field(co, &["color"]).map(str::to_string),
                    })
                }
            } else {
                let s = string_coerced(v);
                (!s.is_empty()).then_some(GestuUiNode::Text {
                    id: None,
                    hidden: false,
                    value: s,
                    style: TextStyleKind::Body,
                    bold: false,
                    italic: false,
                    color: None,
                })
            }
        })
        .collect()
}

fn parse_action(v: Option<&Value>) -> Option<UiAction> {
    parse_action_with_default(v, "submit")
}

fn parse_action_with_default(v: Option<&Value>, default_event: &str) -> Option<UiAction> {
    let obj = v?.as_object()?;
    let kind = str_field(obj, &["type"])
        .unwrap_or("callback")
        .to_ascii_lowercase();
    match kind.as_str() {
        "toggle" => Some(UiAction::Toggle {
            target_id: str_field(obj, &["targetId", "target_id"])
                .unwrap_or_default()
                .to_string(),
        }),
        "open_url" | "url" => Some(UiAction::OpenUrl {
            url: str_field(obj, &["url"]).unwrap_or_default().to_string(),
        }),
        "copy_to_clipboard" | "copy" => Some(UiAction::CopyToClipboard {
            text: string_field_coerced(obj, &["text", "value"]).unwrap_or_default(),
        }),
        "local_reset" | "reset" => {
            let target_form_ids = obj
                .get("targetFormIds")
                .or_else(|| obj.get("target_form_ids"))
                .and_then(Value::as_array)
                .map(|a| a.iter().map(string_coerced).collect())
                .unwrap_or_default();
            Some(UiAction::LocalReset { target_form_ids })
        }
        "local_calc" | "calc" => Some(UiAction::LocalCalc {
            target_id: str_field(obj, &["targetId", "target_id", "target"])
                .unwrap_or_default()
                .to_string(),
            formula: string_field_coerced(obj, &["formula", "expression"]).unwrap_or_default(),
        }),
        _ => {
            let event = str_field(obj, &["event", "name", "id"])
                .unwrap_or(default_event)
                .to_string();
            let mut data = HashMap::new();
            if let Some(d_obj) = obj.get("data").and_then(Value::as_object) {
                for (k, dv) in d_obj {
                    data.insert(k.clone(), string_coerced(dv));
                }
            }
            let collect_from = obj
                .get("collectFrom")
                .or_else(|| obj.get("collect_from"))
                .and_then(Value::as_array)
                .map(|a| a.iter().map(string_coerced).collect())
                .unwrap_or_default();
            Some(UiAction::Callback {
                event,
                data,
                collect_from,
            })
        }
    }
}

fn parse_node_with_warnings(val: &Value, warnings: &mut Vec<String>) -> Option<GestuUiNode> {
    let obj = val.as_object()?;
    let node_type = str_field(obj, &["type", "component", "kind", "node"])?
        .trim()
        .to_ascii_lowercase();
    let id = str_field(obj, &["id"]).map(str::to_string);
    let hidden = obj.get("hidden").and_then(json_bool).unwrap_or(false);

    match node_type.as_str() {
        "column" | "box" | "vstack" | "rows" | "stack" | "container" | "section" | "panel"
        | "group" | "wrapper" => Some(GestuUiNode::Column {
            id,
            hidden,
            children: parse_children_any(obj, &["children", "items", "components"], warnings),
        }),
        "row" | "hstack" | "columns" => Some(GestuUiNode::Row {
            id,
            hidden,
            children: parse_children_any(obj, &["children", "items", "components"], warnings),
        }),
        "card" => Some(GestuUiNode::Card {
            id,
            hidden,
            title: str_field(obj, &["title"]).map(str::to_string),
            children: parse_children_any(obj, &["children", "items", "components"], warnings),
            action: parse_action(obj.get("action")),
        }),
        "grid" => Some(GestuUiNode::Grid {
            id,
            hidden,
            columns: obj
                .get("columns")
                .and_then(json_usize)
                .unwrap_or(2)
                .clamp(1, 4),
            children: parse_children_any(obj, &["children", "items", "components"], warnings),
        }),
        "divider" | "separator" | "hr" => Some(GestuUiNode::Divider { id, hidden }),
        "heading" | "header" => Some(GestuUiNode::Heading {
            id,
            hidden,
            text: string_field_coerced(obj, &["text", "value", "title", "label"])
                .unwrap_or_default(),
            level: obj
                .get("level")
                .and_then(json_usize)
                .unwrap_or(2)
                .clamp(1, 4) as u8,
        }),
        "text" => {
            let raw_val = string_field_coerced(obj, &["value", "text", "content", "label"])
                .unwrap_or_default();
            let style = match str_field(obj, &["style"])
                .unwrap_or("body")
                .to_ascii_lowercase()
                .as_str()
            {
                "headline" | "h1" => TextStyleKind::Headline,
                "title" | "h2" | "h3" => TextStyleKind::Title,
                "caption" | "small" | "muted" => TextStyleKind::Caption,
                _ => TextStyleKind::Body,
            };
            let bold = obj.get("bold").and_then(json_bool).unwrap_or(false)
                || (raw_val.starts_with("**") && raw_val.ends_with("**") && raw_val.len() > 4);
            let value = raw_val.replace("**", "");
            Some(GestuUiNode::Text {
                id,
                hidden,
                value,
                style,
                bold,
                italic: obj.get("italic").and_then(json_bool).unwrap_or(false),
                color: str_field(obj, &["color"]).map(str::to_string),
            })
        }
        "badge" | "tag" | "pill" => Some(GestuUiNode::Badge {
            id,
            hidden,
            value: string_field_coerced(obj, &["value", "label", "text"]).unwrap_or_default(),
            color: str_field(obj, &["color", "variant"]).map(str::to_string),
        }),
        "progress" => {
            let is_pct = obj
                .get("value")
                .and_then(Value::as_str)
                .is_some_and(|s| s.trim().ends_with('%'));
            let raw = obj.get("value").and_then(json_f64).map(|v| v as f32);
            let normalized = raw.map(|v| {
                if is_pct || v > 1.0 {
                    (v / 100.0).clamp(0.0, 1.0)
                } else {
                    v.clamp(0.0, 1.0)
                }
            });
            Some(GestuUiNode::Progress {
                id,
                hidden,
                value: normalized,
                label: str_field(obj, &["label", "title"]).map(str::to_string),
            })
        }
        "stat" | "metric" => Some(GestuUiNode::Stat {
            id,
            hidden,
            value: string_field_coerced(obj, &["value", "metric"]).unwrap_or_default(),
            label: string_field_coerced(obj, &["label", "title"]).unwrap_or_default(),
            description: str_field(obj, &["description", "subtitle", "delta"]).map(str::to_string),
        }),
        "key_value" | "kv" => Some(GestuUiNode::KeyValue {
            id,
            hidden,
            key: string_field_coerced(obj, &["key", "label", "name"]).unwrap_or_default(),
            value: string_field_coerced(obj, &["value", "text"]).unwrap_or_default(),
        }),
        "alert" | "callout" | "banner" => {
            let severity = match str_field(obj, &["severity", "variant", "level"])
                .unwrap_or("info")
                .to_ascii_lowercase()
                .as_str()
            {
                "success" | "ok" => AlertSeverityKind::Success,
                "warning" | "warn" => AlertSeverityKind::Warning,
                "error" | "danger" => AlertSeverityKind::Error,
                _ => AlertSeverityKind::Info,
            };
            Some(GestuUiNode::Alert {
                id,
                hidden,
                title: str_field(obj, &["title"]).map(str::to_string),
                message: string_field_coerced(obj, &["message", "text", "value"])
                    .unwrap_or_default(),
                severity,
            })
        }
        "quote" | "blockquote" => Some(GestuUiNode::Quote {
            id,
            hidden,
            text: string_field_coerced(obj, &["text", "value"]).unwrap_or_default(),
            source: str_field(obj, &["source", "author"]).map(str::to_string),
        }),
        "code" => Some(GestuUiNode::Code {
            id,
            hidden,
            code: string_field_coerced(obj, &["code", "value", "text"]).unwrap_or_default(),
            language: str_field(obj, &["language", "lang"]).map(str::to_string),
        }),
        "list" => Some(GestuUiNode::List {
            id,
            hidden,
            items: parse_list_items(obj, warnings),
            ordered: obj.get("ordered").and_then(json_bool).unwrap_or(false),
        }),
        "table" => {
            let mut header_specs: Vec<(String, String)> = obj
                .get("headers")
                .or_else(|| obj.get("columns"))
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|h| {
                            if let Some(ho) = h.as_object() {
                                let label = string_field_coerced(
                                    ho,
                                    &["label", "title", "header", "name", "key"],
                                )
                                .unwrap_or_default();
                                let key = string_field_coerced(
                                    ho,
                                    &["key", "field", "id", "name", "label"],
                                )
                                .filter(|k| !k.is_empty())
                                .unwrap_or_else(|| label.clone());
                                (label, key)
                            } else {
                                let s = string_coerced(h);
                                (s.clone(), s)
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            let raw_rows = obj
                .get("rows")
                .or_else(|| obj.get("data"))
                .and_then(Value::as_array);
            if header_specs.is_empty()
                && let Some(first_obj) = raw_rows
                    .and_then(|r| r.first())
                    .and_then(Value::as_object)
            {
                header_specs = first_obj
                    .keys()
                    .map(|k| (k.clone(), k.clone()))
                    .collect();
            }
            let headers: Vec<String> = header_specs.iter().map(|(l, _)| l.clone()).collect();
            let rows = raw_rows
                .map(|r| {
                    r.iter()
                        .filter_map(|entry| {
                            if let Some(arr) = entry.as_array() {
                                Some(arr.iter().map(string_coerced).collect())
                            } else if let Some(row_obj) = entry.as_object() {
                                let mapped: Vec<String> = header_specs
                                    .iter()
                                    .map(|(label, key)| {
                                        row_obj
                                            .get(key)
                                            .or_else(|| row_obj.get(label))
                                            .or_else(|| {
                                                let kl = key.to_ascii_lowercase();
                                                let ll = label.to_ascii_lowercase();
                                                row_obj
                                                    .iter()
                                                    .find(|(rk, _)| {
                                                        let rkl = rk.to_ascii_lowercase();
                                                        rkl == kl || rkl == ll
                                                    })
                                                    .map(|(_, rv)| rv)
                                            })
                                            .map(string_coerced)
                                            .unwrap_or_default()
                                    })
                                    .collect();
                                Some(mapped)
                            } else {
                                None
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(GestuUiNode::Table {
                id,
                hidden,
                headers,
                rows,
            })
        }
        "chart" => {
            let chart_type = str_field(obj, &["chartType", "chart_type"])
                .map(|s| s.trim().to_ascii_lowercase());
            let mut labels: Vec<String> = obj
                .get("labels")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(string_coerced).collect())
                .unwrap_or_default();
            let mut values: Vec<f32> = obj
                .get("values")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|v| json_f64(v).unwrap_or(0.0) as f32).collect())
                .unwrap_or_default();
            if values.is_empty()
                && let Some(data_arr) = obj.get("data").and_then(Value::as_array)
            {
                for (idx, item) in data_arr.iter().enumerate() {
                    if let Some(dobj) = item.as_object() {
                        let lbl = string_field_coerced(
                            dobj,
                            &["label", "name", "x", "category", "key"],
                        )
                        .unwrap_or_else(|| format!("#{}", idx + 1));
                        let val = dobj
                            .get("value")
                            .or_else(|| dobj.get("y"))
                            .or_else(|| dobj.get("amount"))
                            .or_else(|| dobj.get("count"))
                            .or_else(|| dobj.get("score"))
                            .and_then(json_f64)
                            .unwrap_or(0.0) as f32;
                        labels.push(lbl);
                        values.push(val);
                    } else if let Some(val) = json_f64(item) {
                        values.push(val as f32);
                    }
                }
            }
            Some(GestuUiNode::Chart {
                id,
                hidden,
                title: str_field(obj, &["title"]).map(str::to_string),
                chart_type,
                labels,
                values,
                color: str_field(obj, &["color"]).map(str::to_string),
            })
        }
        "button" => {
            let variant = match str_field(obj, &["variant"])
                .unwrap_or("filled")
                .to_ascii_lowercase()
                .as_str()
            {
                "outlined" | "outline" => ButtonVariantKind::Outlined,
                "text" | "ghost" => ButtonVariantKind::Text,
                "tonal" | "secondary" => ButtonVariantKind::Tonal,
                _ => ButtonVariantKind::Filled,
            };
            Some(GestuUiNode::Button {
                id,
                hidden,
                label: string_field_coerced(obj, &["label", "text", "title", "value"])
                    .unwrap_or_else(|| "Action".into()),
                variant,
                enabled: obj.get("enabled").and_then(json_bool).unwrap_or(true),
                action: parse_action(obj.get("action")),
            })
        }
        "text_input" | "input" | "text_field" => Some(GestuUiNode::TextInput {
            id: id.unwrap_or_else(|| "input".into()),
            hidden,
            label: str_field(obj, &["label"]).map(str::to_string),
            placeholder: str_field(obj, &["placeholder"]).map(str::to_string),
            value: string_field_coerced(obj, &["value"]),
        }),
        "checkbox" => Some(GestuUiNode::Checkbox {
            id: id.unwrap_or_else(|| "checkbox".into()),
            hidden,
            label: string_field_coerced(obj, &["label", "text"]).unwrap_or_default(),
            checked: obj.get("checked").and_then(json_bool).unwrap_or(false),
        }),
        "switch" | "toggle" => Some(GestuUiNode::Switch {
            id: id.unwrap_or_else(|| "switch".into()),
            hidden,
            label: string_field_coerced(obj, &["label", "text"]).unwrap_or_default(),
            checked: obj.get("checked").and_then(json_bool).unwrap_or(false),
        }),
        "select" | "radio_group" | "dropdown" => {
            let options = obj
                .get("options")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|item| {
                            if let Some(oo) = item.as_object() {
                                let label = string_field_coerced(
                                    oo,
                                    &["label", "text", "title", "name", "value"],
                                )
                                .unwrap_or_default();
                                let value = string_field_coerced(oo, &["value", "id"])
                                    .filter(|v| !v.is_empty())
                                    .unwrap_or_else(|| label.clone());
                                (!label.is_empty() || !value.is_empty())
                                    .then_some(SelectOptionSpec { label, value })
                            } else {
                                let s = string_coerced(item);
                                (!s.is_empty()).then_some(SelectOptionSpec {
                                    label: s.clone(),
                                    value: s,
                                })
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(GestuUiNode::Select {
                id: id.unwrap_or_else(|| "select".into()),
                hidden,
                label: str_field(obj, &["label"]).map(str::to_string),
                options,
                selected: string_field_coerced(obj, &["selected", "value"]),
            })
        }
        "chip_group" | "chips" => {
            let chips = obj
                .get("chips")
                .or_else(|| obj.get("options"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            if let Some(s) = item.as_str() {
                                Some(ChipSpec {
                                    label: s.to_string(),
                                    value: s.to_string(),
                                })
                            } else if let Some(co) = item.as_object() {
                                let label = string_field_coerced(co, &["label", "value"])
                                    .unwrap_or_default();
                                let value = string_field_coerced(co, &["value"])
                                    .filter(|v| !v.is_empty())
                                    .unwrap_or_else(|| label.clone());
                                Some(ChipSpec { label, value })
                            } else {
                                None
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            let sel = str_field(obj, &["selection"])
                .unwrap_or("single")
                .to_ascii_lowercase();
            let multi_flag = obj
                .get("multiSelect")
                .or_else(|| obj.get("multi_select"))
                .and_then(json_bool)
                .unwrap_or(false);
            let selected = parse_string_or_array(obj.get("selected").or_else(|| obj.get("value")));
            Some(GestuUiNode::ChipGroup {
                id: id.unwrap_or_else(|| "chips".into()),
                hidden,
                label: str_field(obj, &["label", "title"]).map(str::to_string),
                chips,
                selected,
                multi: sel == "multi" || multi_flag,
                selectable: sel != "none",
            })
        }
        "choice" => {
            let options = obj
                .get("options")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            if let Some(s) = item.as_str() {
                                Some(ChoiceOptionSpec {
                                    label: s.to_string(),
                                    value: s.to_string(),
                                    detail: None,
                                })
                            } else if let Some(co) = item.as_object() {
                                let label = string_field_coerced(co, &["label", "value"])
                                    .unwrap_or_default();
                                let value = string_field_coerced(co, &["value"])
                                    .filter(|v| !v.is_empty())
                                    .unwrap_or_else(|| label.clone());
                                let detail =
                                    str_field(co, &["detail", "description"]).map(str::to_string);
                                Some(ChoiceOptionSpec {
                                    label,
                                    value,
                                    detail,
                                })
                            } else {
                                None
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            let selected = parse_string_or_array(obj.get("selected").or_else(|| obj.get("value")));
            Some(GestuUiNode::Choice {
                id: id.unwrap_or_else(|| "choice".into()),
                hidden,
                label: str_field(obj, &["label"]).map(str::to_string),
                options,
                selected,
                confirm_label: str_field(obj, &["confirmLabel", "confirm_label"])
                    .map(str::to_string),
                action: parse_action_with_default(obj.get("action"), "choice_confirm"),
            })
        }
        "slider" => {
            let min = obj.get("min").and_then(json_f64).unwrap_or(0.0) as f32;
            let max = obj.get("max").and_then(json_f64).unwrap_or(100.0) as f32;
            let val = obj
                .get("value")
                .and_then(json_f64)
                .map(|v| v as f32)
                .unwrap_or(min)
                .clamp(min, max.max(min));
            let step = obj
                .get("step")
                .and_then(json_f64)
                .map(|v| v as f32)
                .filter(|&s| s > 0.0)
                .unwrap_or_else(|| ((max - min) / 10.0).max(1.0));
            Some(GestuUiNode::Slider {
                id: id.unwrap_or_else(|| "slider".into()),
                hidden,
                label: str_field(obj, &["label"]).map(str::to_string),
                value: val,
                min,
                max: max.max(min),
                step,
            })
        }
        "tabs" => {
            let tabs = obj
                .get("tabs")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|t| {
                            let to = t.as_object()?;
                            Some(TabSpec {
                                label: string_field_coerced(to, &["label", "title"])
                                    .unwrap_or_else(|| "Tab".into()),
                                children: parse_children_any(
                                    to,
                                    &["children", "items", "components"],
                                    warnings,
                                ),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let selected_index = obj
                .get("selectedIndex")
                .or_else(|| obj.get("selected_index"))
                .and_then(json_usize)
                .unwrap_or(0);
            Some(GestuUiNode::Tabs {
                id,
                hidden,
                tabs,
                selected_index,
            })
        }
        "accordion" => Some(GestuUiNode::Accordion {
            id,
            hidden,
            title: string_field_coerced(obj, &["title", "label"]).unwrap_or_default(),
            children: parse_children_any(obj, &["children", "items", "components"], warnings),
            expanded: obj.get("expanded").and_then(json_bool).unwrap_or(false),
        }),
        "image" | "illustration" => Some(GestuUiNode::Image {
            id,
            hidden,
            svg: str_field(obj, &["svg", "src", "content", "code"])
                .filter(|s| s.to_ascii_lowercase().contains("<svg"))
                .map(str::to_string),
            alt: string_field_coerced(obj, &["alt", "caption", "title"]),
            height: obj.get("height").and_then(json_f64).map(|h| h as f32),
        }),
        "icon" => Some(GestuUiNode::Icon {
            id,
            hidden,
            name: string_field_coerced(obj, &["name", "icon", "value"]).unwrap_or_default(),
            size: obj
                .get("size")
                .and_then(json_f64)
                .unwrap_or(24.0)
                .clamp(12.0, 72.0) as f32,
            color: str_field(obj, &["color"]).map(str::to_string),
        }),
        "avatar" => Some(GestuUiNode::Avatar {
            id,
            hidden,
            name: string_field_coerced(obj, &["name", "label", "value"]).unwrap_or_default(),
            size: obj
                .get("size")
                .and_then(json_f64)
                .unwrap_or(40.0)
                .clamp(24.0, 80.0) as f32,
        }),
        "countdown" | "timer" => Some(GestuUiNode::Countdown {
            id,
            hidden,
            seconds: obj
                .get("seconds")
                .and_then(json_f64)
                .unwrap_or(60.0)
                .clamp(0.0, 86_400.0) as u64,
            label: string_field_coerced(obj, &["label", "title"]),
            action: parse_action(obj.get("action")),
        }),
        _ => {
            // Resilient fallback: never silently drop a subtree or readable leaf for unknown node types.
            let children = parse_children_any(obj, &["children", "items", "components"], warnings);
            if !children.is_empty() {
                warnings.push(format!("Unknown node type '{node_type}' unwrapped as column"));
                return Some(GestuUiNode::Column {
                    id,
                    hidden,
                    children,
                });
            }
            if let Some(text) =
                string_field_coerced(obj, &["text", "value", "label", "title", "message"])
                    .filter(|s| !s.trim().is_empty())
            {
                warnings.push(format!("Unknown node type '{node_type}' rendered as text"));
                return Some(GestuUiNode::Text {
                    id,
                    hidden,
                    value: text,
                    style: TextStyleKind::Body,
                    bold: false,
                    italic: false,
                    color: str_field(obj, &["color"]).map(str::to_string),
                });
            }
            warnings.push(format!("Skipped unknown node type '{node_type}'"));
            None
        }
    }
}

struct UiRenderState<'a, 'b> {
    palette: &'a GestuPalette,
    card_key: String,
    ui_ctx: Option<&'a mut DynamicUiContext<'b>>,
    preview_store: Option<Arc<Mutex<DynamicUiStore>>>,
    preview_inputs: Option<Arc<Mutex<HashMap<String, Entity<InputState>>>>>,
    preview_callback: Option<UiCallbackFn>,
    next_id: usize,
}

impl<'a, 'b> UiRenderState<'a, 'b> {
    fn alloc_id(&mut self, kind: &str) -> SharedString {
        let id = self.next_id;
        self.next_id += 1;
        SharedString::from(format!("{}-dui-{kind}-{id}", self.card_key))
    }

    fn store_clone(&self) -> Option<Arc<Mutex<DynamicUiStore>>> {
        self.ui_ctx
            .as_deref()
            .map(|c| c.store.clone())
            .or_else(|| self.preview_store.clone())
    }

    fn action_handles(
        &self,
    ) -> Option<(
        Arc<Mutex<DynamicUiStore>>,
        Arc<Mutex<HashMap<String, Entity<InputState>>>>,
        UiCallbackFn,
    )> {
        if let Some(ctx) = self.ui_ctx.as_deref() {
            Some((
                ctx.store.clone(),
                ctx.inputs.clone(),
                ctx.on_callback.clone(),
            ))
        } else if let (Some(store), Some(inputs), Some(cb)) = (
            self.preview_store.clone(),
            self.preview_inputs.clone(),
            self.preview_callback.clone(),
        ) {
            Some((store, inputs, cb))
        } else {
            None
        }
    }

    fn is_hidden(&self, node_id: Option<&str>) -> bool {
        let Some(nid) = node_id else { return false };
        let Some(store) = self.store_clone() else {
            return false;
        };
        lock_recover(&store)
            .card(&self.card_key)
            .is_some_and(|c| c.hidden_ids.contains(nid))
    }

    fn get_value(&self, field_id: &str) -> Option<String> {
        let store = self.store_clone()?;
        lock_recover(&store)
            .card(&self.card_key)
            .and_then(|c| c.values.get(field_id).cloned())
    }

    fn get_multi(&self, field_id: &str) -> Option<Vec<String>> {
        let store = self.store_clone()?;
        lock_recover(&store)
            .card(&self.card_key)
            .and_then(|c| c.multi_values.get(field_id).cloned())
    }
}

static SAVED_UI_CARD_KEYS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn saved_ui_card_keys() -> &'static Mutex<HashSet<String>> {
    SAVED_UI_CARD_KEYS.get_or_init(|| Mutex::new(HashSet::new()))
}

static PREVIEW_INPUTS: OnceLock<Arc<Mutex<HashMap<String, Entity<InputState>>>>> = OnceLock::new();

fn preview_inputs_store() -> Arc<Mutex<HashMap<String, Entity<InputState>>>> {
    PREVIEW_INPUTS
        .get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
        .clone()
}

/// Extracts a human-readable title from a `GestuUiNode` tree (used when saving cards to Studio).
pub fn extract_node_title(node: &GestuUiNode) -> String {
    fn walk(node: &GestuUiNode) -> Option<String> {
        match node {
            GestuUiNode::Card {
                title, children, ..
            } => {
                if let Some(t) = title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    return Some(t.to_string());
                }
                children.iter().find_map(walk)
            }
            GestuUiNode::Heading { text, .. } => {
                let t = text.trim();
                (!t.is_empty()).then(|| t.to_string())
            }
            GestuUiNode::Text { value, style, .. }
                if matches!(style, TextStyleKind::Headline | TextStyleKind::Title) =>
            {
                let t = value.trim();
                (!t.is_empty()).then(|| t.to_string())
            }
            GestuUiNode::Column { children, .. }
            | GestuUiNode::Row { children, .. }
            | GestuUiNode::Grid { children, .. } => children.iter().find_map(walk),
            GestuUiNode::Tabs { tabs, .. } => {
                tabs.iter().find_map(|t| t.children.iter().find_map(walk))
            }
            _ => None,
        }
    }
    walk(node).unwrap_or_else(|| "Interactive Card".to_string())
}

/// Renders a parsed `GestuUiNode` tree natively in GPUI using Gestu's active palette.
#[allow(dead_code)]
pub fn render_gestu_ui_card(
    node: &GestuUiNode,
    palette: &GestuPalette,
    card_key: &str,
    ui_ctx: Option<&mut DynamicUiContext<'_>>,
) -> AnyElement {
    render_gestu_ui_card_with_source(node, None, palette, card_key, ui_ctx)
}

/// Renders a parsed `GestuUiNode` card with an optional raw JSON source so chat cards expose a
/// quiet `"Save to Studio"` action that persists the card into `SavedAppsStore`.
pub fn render_gestu_ui_card_with_source(
    node: &GestuUiNode,
    raw_json: Option<&str>,
    palette: &GestuPalette,
    card_key: &str,
    ui_ctx: Option<&mut DynamicUiContext<'_>>,
) -> AnyElement {
    let line = hairline(palette);
    if let Some(ctx) = ui_ctx.as_deref() {
        let mut guard = lock_recover(&ctx.store);
        seed_card_defaults(node, &mut guard, card_key);
    }
    let mut state = UiRenderState {
        palette,
        card_key: card_key.to_string(),
        ui_ctx,
        preview_store: None,
        preview_inputs: None,
        preview_callback: None,
        next_id: 0,
    };
    let inner = render_node(node, &mut state);

    let card_body = if matches!(node, GestuUiNode::Card { .. }) {
        inner
    } else {
        div()
            .w_full()
            .min_w_0()
            .my(px(4.0))
            .p(px(14.0))
            .rounded(px(GestuRadius::CARD))
            .border_1()
            .border_color(line)
            .bg(argb_to_hsla(palette.surface_container_low))
            .child(inner)
            .into_any_element()
    };

    let Some(json_src) = raw_json.map(str::trim).filter(|s| !s.is_empty()) else {
        return card_body;
    };

    let sem = GestuSemantics::for_palette(palette);
    let is_saved = lock_recover(&saved_ui_card_keys()).contains(card_key);
    let title = extract_node_title(node);
    let json_owned = json_src.to_string();
    let ck_owned = card_key.to_string();
    let save_btn_id = SharedString::from(format!("{card_key}-save-studio"));

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(card_body)
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .child(
                    div()
                        .id(save_btn_id)
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(4.0))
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
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if is_saved {
                            argb_to_hsla(sem.on_status_ok_container)
                        } else {
                            argb_to_hsla(palette.on_surface_variant)
                        })
                        .on_click(move |_, _, app| {
                            crate::ui::studio::save_gestu_ui_to_studio(
                                &title,
                                "Gestu-UI",
                                "Saved from chat",
                                &json_owned,
                            );
                            lock_recover(&saved_ui_card_keys()).insert(ck_owned.clone());
                            app.refresh_windows();
                        })
                        .child(icon(
                            if is_saved {
                                IconName::Check
                            } else {
                                IconName::Bookmark
                            },
                            px(11.5),
                            if is_saved {
                                argb_to_hsla(sem.on_status_ok_container)
                            } else {
                                argb_to_hsla(palette.on_surface_variant)
                            },
                        ))
                        .child(if is_saved {
                            "Saved to Studio"
                        } else {
                            "Save to Studio"
                        }),
                ),
        )
        .into_any_element()
}

/// Renders a live interactive `GestuUiNode` inside Studio's Live Preview & Runner pane
/// (where only `&App` is available at render time, while clicks receive `&mut Window, &mut App`).
pub fn render_gestu_ui_preview(
    node: &GestuUiNode,
    palette: &GestuPalette,
    card_key: &str,
    store: Arc<Mutex<DynamicUiStore>>,
    on_callback: UiCallbackFn,
) -> AnyElement {
    let line = hairline(palette);
    {
        let mut guard = lock_recover(&store);
        seed_card_defaults(node, &mut guard, card_key);
    }
    let mut state = UiRenderState {
        palette,
        card_key: card_key.to_string(),
        ui_ctx: None,
        preview_store: Some(store),
        preview_inputs: Some(preview_inputs_store()),
        preview_callback: Some(on_callback),
        next_id: 0,
    };
    let inner = render_node(node, &mut state);
    if matches!(node, GestuUiNode::Card { .. }) {
        inner
    } else {
        div()
            .w_full()
            .min_w_0()
            .p(px(GestuSpacing::MD))
            .rounded(px(GestuRadius::CARD))
            .border_1()
            .border_color(line)
            .bg(argb_to_hsla(palette.surface_container_low))
            .child(inner)
            .into_any_element()
    }
}

/// When each countdown (by card and id) first appeared, and whether it has fired.
static COUNTDOWNS: Mutex<Option<HashMap<String, (std::time::Instant, bool)>>> = Mutex::new(None);
/// Countdown instance keys that currently have a single in-flight 1s refresh timer.
static ACTIVE_COUNTDOWN_TIMERS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn active_countdown_timers() -> &'static Mutex<HashSet<String>> {
    ACTIVE_COUNTDOWN_TIMERS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Claims the single in-flight 1s tick slot for `key`. Returns `true` only if no timer
/// is currently pending for this countdown instance, preventing per-frame timer storms.
fn try_schedule_countdown_tick(key: &str) -> bool {
    lock_recover(active_countdown_timers()).insert(key.to_string())
}

fn finish_countdown_tick(key: &str) {
    lock_recover(active_countdown_timers()).remove(key);
}

/// Seconds left on a countdown that started the first time it was drawn.
fn countdown_remaining(key: &str, seconds: u64) -> u64 {
    let mut guard = lock_recover(&COUNTDOWNS);
    let map = guard.get_or_insert_with(HashMap::new);
    let (start, _) = *map
        .entry(key.to_string())
        .or_insert((std::time::Instant::now(), false));
    seconds.saturating_sub(start.elapsed().as_secs())
}

/// True exactly once per countdown, when it reaches zero.
fn countdown_fire_once(key: &str) -> bool {
    let mut guard = lock_recover(&COUNTDOWNS);
    let map = guard.get_or_insert_with(HashMap::new);
    match map.get_mut(key) {
        Some(entry) if !entry.1 => {
            entry.1 = true;
            true
        }
        _ => false,
    }
}

/// The glyph for an `icon` node: an emoji name passes through; a Material-style or kebab-case
/// name maps to the closest emoji, so every common icon draws something meaningful.
fn icon_glyph(name: &str) -> String {
    let n = name.trim();
    if n.chars().any(|c| !c.is_ascii()) {
        return n.to_string();
    }
    let normalized = n.to_ascii_lowercase().replace(['-', ' '], "_");
    let g = match normalized.as_str() {
        "home" => "🏠",
        "settings" | "cog" | "gear" => "⚙️",
        "search" => "🔍",
        "add" | "plus" => "➕",
        "minus" | "remove" => "➖",
        "delete" | "trash" | "trash_2" => "🗑️",
        "edit" | "pencil" => "✏️",
        "check" => "✔️",
        "check_circle" | "verified" => "✅",
        "close" | "x" => "✖️",
        "arrow_back" | "arrow_left" => "⬅️",
        "arrow_forward" | "arrow_right" => "➡️",
        "arrow_up" => "⬆️",
        "arrow_down" => "⬇️",
        "star" => "⭐",
        "favorite" | "heart" => "❤️",
        "share" => "🔗",
        "info" => "ℹ️",
        "warning" | "alert" | "alert_triangle" => "⚠️",
        "person" | "user" | "account_circle" => "👤",
        "group" | "users" => "👥",
        "mail" | "email" | "envelope" => "✉️",
        "phone" | "call" => "📞",
        "calendar" | "calendar_days" => "📅",
        "location" | "pin" | "map_pin" => "📍",
        "refresh" | "sync" => "🔄",
        "menu" => "☰",
        "more" => "⋯",
        "send" => "📤",
        "notifications" | "bell" => "🔔",
        "trending_up" => "📈",
        "trending_down" => "📉",
        "trending_flat" => "➖",
        "thumb_up" => "👍",
        "thumb_down" => "👎",
        "visibility" | "eye" => "👁️",
        "lock" | "shield" => "🔒",
        "shopping_cart" | "cart" => "🛒",
        "play" => "▶️",
        "pause" => "⏸️",
        "stop" => "⏹️",
        "download" => "⬇️",
        "upload" => "⬆️",
        "cloud" => "☁️",
        "attachment" | "paperclip" => "📎",
        "link" => "🔗",
        "code" | "terminal" => "💻",
        "build" | "wrench" => "🛠️",
        "bug" => "🐞",
        "lightbulb" | "idea" => "💡",
        "science" | "flask" => "🔬",
        "school" | "graduation_cap" => "🎓",
        "work" | "briefcase" => "💼",
        "language" | "earth" | "globe" | "translate" => "🌐",
        "folder" | "directory" => "📁",
        "file" | "document" | "file_text" => "📄",
        "dark_mode" | "moon" => "🌙",
        "light_mode" | "sun" => "☀️",
        "bolt" | "zap" => "⚡",
        "fire" | "flame" => "🔥",
        "rocket" => "🚀",
        "money" | "dollar" | "dollar_sign" | "currency" => "💰",
        "percent" | "percentage" => "%",
        "credit_card" => "💳",
        "receipt" => "🧾",
        "inventory" | "package" | "box" => "📦",
        "category" => "🗂️",
        "dashboard" | "analytics" | "chart" | "show_chart" | "bar_chart" => "📊",
        "pie_chart" => "🥧",
        "clock" | "time" => "🕒",
        "timer" | "alarm" => "⏰",
        "task" => "☑️",
        "bookmark" => "🔖",
        "flag" => "🚩",
        "tag" => "🏷️",
        "copy" | "paste" => "📋",
        "cut" => "✂️",
        "undo" => "↩️",
        "redo" => "↪️",
        "filter" => "🧹",
        "sort" => "↕️",
        "swap" => "🔀",
        "wifi" => "📶",
        "bluetooth" => "🔵",
        "battery" => "🔋",
        "speed" | "gauge" => "⏱️",
        "health" => "🩺",
        "fitness" => "🏋️",
        "food" => "🍽️",
        "coffee" => "☕",
        "airplane" | "plane" => "✈️",
        "hotel" => "🏨",
        "car" => "🚗",
        "map" => "🗺️",
        "compass" => "🧭",
        "pet" => "🐾",
        "leaf" => "🍃",
        "water" => "💧",
        "weather" => "⛅",
        "party" => "🎉",
        "trophy" => "🏆",
        "medal" => "🏅",
        "premium" | "gem" => "💎",
        _ => "•",
    };
    g.to_string()
}

fn parse_css_hex_argb(raw: &str) -> Option<u32> {
    let hex = raw.trim().strip_prefix('#')?;
    match hex.len() {
        3 => {
            let r = u32::from_str_radix(&hex[0..1], 16).ok()?;
            let g = u32::from_str_radix(&hex[1..2], 16).ok()?;
            let b = u32::from_str_radix(&hex[2..3], 16).ok()?;
            Some(0xFF00_0000 | ((r * 17) << 16) | ((g * 17) << 8) | (b * 17))
        }
        6 => {
            let rgb = u32::from_str_radix(hex, 16).ok()?;
            Some(0xFF00_0000 | rgb)
        }
        8 => u32::from_str_radix(hex, 16).ok(),
        _ => None,
    }
}

fn color_from_name(name: Option<&str>, palette: &GestuPalette) -> gpui_kit::Hsla {
    let Some(raw) = name.map(str::trim).filter(|s| !s.is_empty()) else {
        return argb_to_hsla(palette.on_background);
    };
    if let Some(argb) = parse_css_hex_argb(raw) {
        return argb_to_hsla(argb);
    }
    let sem = GestuSemantics::for_palette(palette);
    match raw.to_ascii_lowercase().as_str() {
        "primary" => argb_to_hsla(palette.primary),
        "secondary" => argb_to_hsla(palette.secondary),
        "tertiary" => argb_to_hsla(palette.tertiary),
        "success" | "ok" | "green" => argb_to_hsla(sem.status_ok),
        "warning" | "warn" | "amber" | "yellow" => argb_to_hsla(sem.status_warn),
        "error" | "danger" | "red" => argb_to_hsla(palette.error),
        "muted" | "variant" => argb_to_hsla(palette.on_surface_variant),
        _ => argb_to_hsla(palette.on_background),
    }
}

fn execute_action(
    action: &UiAction,
    card_key: &str,
    store: &Arc<Mutex<DynamicUiStore>>,
    inputs: &Arc<Mutex<HashMap<String, Entity<InputState>>>>,
    on_callback: &UiCallbackFn,
    window: &mut Window,
    cx: &mut App,
) {
    match action {
        UiAction::Callback {
            event,
            data,
            collect_from,
        } => {
            let live_inputs: HashMap<String, String> = {
                let guard = lock_recover(&inputs);
                guard
                    .iter()
                    .map(|(k, ent)| (k.clone(), ent.read(cx).value().to_string()))
                    .collect()
            };
            let mut merged = lock_recover(&store).collect_form_values(
                card_key,
                (!collect_from.is_empty()).then_some(collect_from.as_slice()),
                &live_inputs,
            );
            for (k, v) in data {
                merged.insert(k.clone(), v.clone());
            }
            on_callback(event.clone(), merged);
        }
        UiAction::Toggle { target_id } => {
            if !target_id.is_empty() {
                let mut guard = lock_recover(&store);
                let c = guard.card_mut(card_key);
                if !c.hidden_ids.remove(target_id) {
                    c.hidden_ids.insert(target_id.clone());
                }
                cx.refresh_windows();
            }
        }
        UiAction::OpenUrl { url } => {
            let t = url.trim();
            let lower = t.to_ascii_lowercase();
            if lower.starts_with("https://")
                || lower.starts_with("http://")
                || lower.starts_with("mailto:")
            {
                cx.open_url(t);
            }
        }
        UiAction::CopyToClipboard { text } => {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        }
        UiAction::LocalReset { target_form_ids } => {
            {
                let mut guard = lock_recover(&store);
                let c = guard.card_mut(card_key);
                if target_form_ids.is_empty() {
                    c.values.clear();
                    c.multi_values.clear();
                } else {
                    for id in target_form_ids {
                        c.values.remove(id);
                        c.multi_values.remove(id);
                    }
                }
            }
            let prefix = format!("{card_key}:");
            let to_clear: Vec<Entity<InputState>> = {
                let guard = lock_recover(&inputs);
                guard
                    .iter()
                    .filter(|(k, _)| {
                        k.strip_prefix(&prefix).is_some_and(|f| {
                            target_form_ids.is_empty() || target_form_ids.iter().any(|t| t == f)
                        })
                    })
                    .map(|(_, e)| e.clone())
                    .collect()
            };
            for ent in to_clear {
                ent.update(cx, |st, cx_in| st.set_value("", window, cx_in));
            }
            cx.refresh_windows();
        }
        UiAction::LocalCalc { target_id, formula } => {
            if target_id.is_empty() {
                return;
            }
            let prefix = format!("{card_key}:");
            let live_inputs: HashMap<String, String> = {
                let guard = lock_recover(&inputs);
                guard
                    .iter()
                    .filter_map(|(k, ent)| {
                        k.strip_prefix(&prefix)
                            .map(|f| (f.to_string(), ent.read(cx).value().to_string()))
                    })
                    .collect()
            };
            let mut vars = lock_recover(&store)
                .card(card_key)
                .map(|c| c.values.clone())
                .unwrap_or_default();
            vars.extend(live_inputs);
            let Some(result) = eval_formula(formula, &vars) else {
                return;
            };
            let text = format_calc(result);
            lock_recover(&store)
                .card_mut(card_key)
                .values
                .insert(target_id.clone(), text.clone());
            let target_input = lock_recover(&inputs)
                .get(&format!("{card_key}:{target_id}"))
                .cloned();
            if let Some(ent) = target_input {
                ent.update(cx, |st, cx_in| st.set_value(text.clone(), window, cx_in));
            }
            cx.refresh_windows();
        }
    }
}

/// A calculated value as a person would write it: whole numbers without decimals, others to
/// at most two places.
fn format_calc(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Evaluates a `local_calc` formula: numbers, field ids (looked up in `vars`, non-numeric
/// characters such as `$` and `,` ignored), `+ - * / %`, parentheses, and `min`, `max`, `round`,
/// `abs`, `floor`, `ceil`. Anything else makes the whole formula fail rather than guess.
pub fn eval_formula(formula: &str, vars: &HashMap<String, String>) -> Option<f64> {
    struct P<'a> {
        s: &'a [u8],
        i: usize,
        vars: &'a HashMap<String, String>,
    }
    impl P<'_> {
        fn ws(&mut self) {
            while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
                self.i += 1;
            }
        }
        fn expr(&mut self) -> Option<f64> {
            let mut v = self.term()?;
            loop {
                self.ws();
                match self.s.get(self.i) {
                    Some(b'+') => {
                        self.i += 1;
                        v += self.term()?;
                    }
                    Some(b'-') => {
                        self.i += 1;
                        v -= self.term()?;
                    }
                    _ => return Some(v),
                }
            }
        }
        fn term(&mut self) -> Option<f64> {
            let mut v = self.factor()?;
            loop {
                self.ws();
                match self.s.get(self.i) {
                    Some(b'*') => {
                        self.i += 1;
                        v *= self.factor()?;
                    }
                    Some(b'/') => {
                        self.i += 1;
                        let d = self.factor()?;
                        if d == 0.0 {
                            return None;
                        }
                        v /= d;
                    }
                    Some(b'%') => {
                        self.i += 1;
                        let d = self.factor()?;
                        if d == 0.0 {
                            return None;
                        }
                        v %= d;
                    }
                    _ => return Some(v),
                }
            }
        }
        fn factor(&mut self) -> Option<f64> {
            self.ws();
            match self.s.get(self.i)? {
                b'-' => {
                    self.i += 1;
                    Some(-self.factor()?)
                }
                b'(' => {
                    self.i += 1;
                    let v = self.expr()?;
                    self.ws();
                    (self.s.get(self.i) == Some(&b')')).then(|| self.i += 1)?;
                    Some(v)
                }
                c if c.is_ascii_digit() || *c == b'.' => {
                    let st = self.i;
                    while self.i < self.s.len()
                        && (self.s[self.i].is_ascii_digit() || self.s[self.i] == b'.')
                    {
                        self.i += 1;
                    }
                    std::str::from_utf8(&self.s[st..self.i]).ok()?.parse().ok()
                }
                c if c.is_ascii_alphabetic() || *c == b'_' => {
                    let st = self.i;
                    while self.i < self.s.len()
                        && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'_')
                    {
                        self.i += 1;
                    }
                    let name = std::str::from_utf8(&self.s[st..self.i]).ok()?;
                    self.ws();
                    if self.s.get(self.i) == Some(&b'(') {
                        self.i += 1;
                        let mut args = vec![self.expr()?];
                        loop {
                            self.ws();
                            match self.s.get(self.i)? {
                                b',' => {
                                    self.i += 1;
                                    args.push(self.expr()?);
                                }
                                b')' => {
                                    self.i += 1;
                                    break;
                                }
                                _ => return None,
                            }
                        }
                        return match name {
                            "min" => args.into_iter().reduce(f64::min),
                            "max" => args.into_iter().reduce(f64::max),
                            "round" => Some(args[0].round()),
                            "abs" => Some(args[0].abs()),
                            "floor" => Some(args[0].floor()),
                            "ceil" => Some(args[0].ceil()),
                            _ => None,
                        };
                    }
                    let raw = self.vars.get(name)?;
                    let cleaned: String = raw
                        .chars()
                        .filter(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
                        .collect();
                    cleaned.parse().ok()
                }
                _ => None,
            }
        }
    }
    let mut p = P {
        s: formula.as_bytes(),
        i: 0,
        vars,
    };
    let v = p.expr()?;
    p.ws();
    (p.i == p.s.len() && v.is_finite()).then_some(v)
}

fn render_node(node: &GestuUiNode, st: &mut UiRenderState<'_, '_>) -> AnyElement {
    let palette = st.palette;
    let line = hairline(palette);

    let node_id = node.node_id();
    let initially_hidden = node.is_initially_hidden();
    if st.is_hidden(node_id) || (initially_hidden && (node_id.is_none() || st.store_clone().is_none())) {
        return div().into_any_element();
    }

    match node {
        GestuUiNode::Column { children, .. } => {
            let mut col = div().w_full().min_w_0().flex().flex_col().gap(px(8.0));
            for ch in children {
                col = col.child(render_node(ch, st));
            }
            col.into_any_element()
        }
        GestuUiNode::Row { children, .. } => {
            let mut row = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0));
            for ch in children {
                row = row.child(render_node(ch, st));
            }
            row.into_any_element()
        }
        GestuUiNode::Card {
            title,
            children,
            action,
            ..
        } => {
            let mut inner = div().w_full().min_w_0().flex().flex_col().gap(px(8.0));
            if let Some(t) = title {
                inner = inner.child(
                    div()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(t.clone()),
                );
            }
            for ch in children {
                inner = inner.child(render_node(ch, st));
            }
            let card_id = st.alloc_id("card");
            let mut card = div()
                .id(card_id)
                .w_full()
                .min_w_0()
                .my(px(2.0))
                .p(px(14.0))
                .rounded(px(14.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container_low))
                .child(inner);
            if let Some(act) = action.clone()
                && let Some((store, inputs, cb)) = st.action_handles()
            {
                let ck = st.card_key.clone();
                card = card
                    .cursor_pointer()
                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container)))
                    .on_click(move |_, window, cx| {
                        execute_action(&act, &ck, &store, &inputs, &cb, window, cx);
                    });
            }
            card.into_any_element()
        }
        GestuUiNode::Grid {
            columns, children, ..
        } => {
            let cols = (*columns).clamp(1, 4);
            let mut outer = div().w_full().min_w_0().flex().flex_col().gap(px(8.0));
            for chunk in children.chunks(cols) {
                let mut row = div().w_full().min_w_0().flex().flex_row().gap(px(8.0));
                for ch in chunk {
                    row = row.child(div().flex_1().min_w_0().child(render_node(ch, st)));
                }
                outer = outer.child(row);
            }
            outer.into_any_element()
        }
        GestuUiNode::Divider { .. } => div()
            .w_full()
            .h(px(1.0))
            .my(px(4.0))
            .bg(line)
            .into_any_element(),
        GestuUiNode::Heading { text, level, .. } => {
            let size = match level {
                1 => px(19.0),
                2 => px(16.5),
                3 => px(15.0),
                _ => px(14.0),
            };
            div()
                .w_full()
                .min_w_0()
                .text_size(size)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child(text.clone())
                .into_any_element()
        }
        GestuUiNode::Text {
            value,
            style,
            bold,
            italic,
            color,
            ..
        } => {
            let (sz, default_weight, default_col) = match style {
                TextStyleKind::Headline => (
                    px(18.0),
                    FontWeight::SEMIBOLD,
                    argb_to_hsla(palette.on_background),
                ),
                TextStyleKind::Title => (
                    px(15.5),
                    FontWeight::SEMIBOLD,
                    argb_to_hsla(palette.on_background),
                ),
                TextStyleKind::Body => (
                    px(14.0),
                    FontWeight::NORMAL,
                    argb_to_hsla(palette.on_background),
                ),
                TextStyleKind::Caption => (
                    px(12.0),
                    FontWeight::NORMAL,
                    argb_to_hsla(palette.on_surface_variant),
                ),
            };
            let col = if color.is_some() {
                color_from_name(color.as_deref(), palette)
            } else {
                default_col
            };
            let mut el = div()
                .min_w_0()
                .text_size(sz)
                .line_height(sz * 1.45)
                .font_weight(if *bold {
                    FontWeight::BOLD
                } else {
                    default_weight
                })
                .text_color(col);
            if *italic {
                el = el.italic();
            }
            el.child(value.clone()).into_any_element()
        }
        GestuUiNode::Badge { value, color, .. } => {
            let sem = GestuSemantics::for_palette(palette);
            let (bg, fg) = if let Some(argb) = color.as_deref().and_then(parse_css_hex_argb) {
                (argb_alpha(argb, 0.22), argb_to_hsla(argb))
            } else {
                match color.as_deref().map(str::to_ascii_lowercase).as_deref() {
                    Some("secondary") => (
                        argb_to_hsla(palette.secondary_container),
                        argb_to_hsla(palette.on_secondary_container),
                    ),
                    Some("error" | "danger") => (
                        argb_to_hsla(palette.error_container),
                        argb_to_hsla(palette.on_error_container),
                    ),
                    Some("warning" | "warn") => (
                        argb_to_hsla(sem.status_warn_container),
                        argb_to_hsla(sem.on_status_warn_container),
                    ),
                    Some("success" | "ok") => (
                        argb_to_hsla(sem.status_ok_container),
                        argb_to_hsla(sem.on_status_ok_container),
                    ),
                    _ => (
                        argb_to_hsla(palette.primary_container),
                        argb_to_hsla(palette.on_primary_container),
                    ),
                }
            };
            div()
                .px(px(9.0))
                .py(px(3.0))
                .rounded(px(999.0))
                .bg(bg)
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(fg)
                .child(value.clone())
                .into_any_element()
        }
        GestuUiNode::Progress { value, label, .. } => {
            let pct = value.unwrap_or(0.5).clamp(0.0, 1.0);
            let mut col = div().w_full().min_w_0().flex().flex_col().gap(px(4.0));
            if let Some(lbl) = label {
                col = col.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .text_size(px(12.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(lbl.clone())
                        .child(format!("{}%", (pct * 100.0).round() as u32)),
                );
            }
            col.child(
                div()
                    .w_full()
                    .h(px(7.0))
                    .rounded(px(999.0))
                    .bg(argb_to_hsla(palette.surface_container_high))
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(gpui_kit::relative(pct))
                            .rounded(px(999.0))
                            .bg(argb_to_hsla(palette.primary)),
                    ),
            )
            .into_any_element()
        }
        GestuUiNode::Stat {
            id,
            value,
            label,
            description,
            ..
        } => {
            // A local_calc result written to this stat replaces its value.
            let shown = id
                .as_deref()
                .and_then(|i| st.get_value(i))
                .unwrap_or_else(|| value.clone());
            div()
                .min_w(px(120.0))
                .p(px(12.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(label.clone()),
                )
                .child(
                    div()
                        .text_size(px(22.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(argb_to_hsla(palette.primary))
                        .child(shown),
                )
                .when_some(description.clone(), |el, d| {
                    el.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(d),
                    )
                })
                .into_any_element()
        }
        GestuUiNode::KeyValue { key, value, .. } => div()
            .w_full()
            .min_w_0()
            .py(px(4.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .border_b_1()
            .border_color(line)
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(key.clone()),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(argb_to_hsla(palette.on_background))
                    .child(value.clone()),
            )
            .into_any_element(),
        GestuUiNode::Alert {
            title,
            message,
            severity,
            ..
        } => {
            let (bg, border, fg, icon) = match severity {
                AlertSeverityKind::Info => (
                    argb_alpha(palette.primary_container, 0.7),
                    argb_alpha(palette.primary, 0.45),
                    argb_to_hsla(palette.on_primary_container),
                    "ℹ",
                ),
                AlertSeverityKind::Success => (
                    argb_alpha(palette.tertiary, 0.16),
                    argb_alpha(palette.tertiary, 0.45),
                    argb_to_hsla(palette.on_background),
                    "✓",
                ),
                AlertSeverityKind::Warning => (
                    argb_alpha(palette.secondary, 0.16),
                    argb_alpha(palette.secondary, 0.5),
                    argb_to_hsla(palette.on_background),
                    "⚠",
                ),
                AlertSeverityKind::Error => (
                    argb_to_hsla(palette.error_container),
                    argb_alpha(palette.error, 0.5),
                    argb_to_hsla(palette.on_error_container),
                    "✕",
                ),
            };
            div()
                .w_full()
                .min_w_0()
                .p(px(12.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(border)
                .bg(bg)
                .flex()
                .flex_row()
                .items_start()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(fg)
                        .child(icon),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .when_some(title.clone(), |el, t| {
                            el.child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(fg)
                                    .child(t),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(fg)
                                .child(message.clone()),
                        ),
                )
                .into_any_element()
        }
        GestuUiNode::Quote { text, source, .. } => div()
            .w_full()
            .min_w_0()
            .pl(px(12.0))
            .py(px(4.0))
            .border_l_2()
            .border_color(argb_to_hsla(palette.primary))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .italic()
                    .text_size(px(13.5))
                    .text_color(argb_to_hsla(palette.on_background))
                    .child(text.clone()),
            )
            .when_some(source.clone(), |el, s| {
                el.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(format!("— {s}")),
                )
            })
            .into_any_element(),
        GestuUiNode::Code { code, language, .. } => {
            let copy_id = st.alloc_id("code-copy");
            let code_copy = code.clone();
            div()
                .w_full()
                .min_w_0()
                .rounded(px(10.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(10.0))
                        .py(px(5.0))
                        .border_b_1()
                        .border_color(line)
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_family("JetBrains Mono")
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(language.clone().unwrap_or_else(|| "code".into())),
                        )
                        .child(
                            div()
                                .id(copy_id)
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                                .text_size(px(11.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        code_copy.clone(),
                                    ));
                                })
                                .child("Copy"),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .overflow_x_scrollbar()
                        .p(px(10.0))
                        .font_family("JetBrains Mono")
                        .text_size(px(12.0))
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(code.clone()),
                )
                .into_any_element()
        }
        GestuUiNode::List { items, ordered, .. } => {
            let mut list = div().w_full().min_w_0().flex().flex_col().gap(px(4.0));
            for (i, item) in items.iter().enumerate() {
                let marker = if *ordered {
                    format!("{}.", i + 1)
                } else {
                    "•".into()
                };
                list = list.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(argb_to_hsla(palette.primary))
                                .child(marker),
                        )
                        .child(div().flex_1().min_w_0().child(render_node(item, st))),
                );
            }
            list.into_any_element()
        }
        GestuUiNode::Table { headers, rows, .. } => {
            let cols = headers
                .len()
                .max(rows.iter().map(Vec::len).max().unwrap_or(0))
                .max(1);
            let mut tbl = div()
                .w_full()
                .min_w_0()
                .rounded(px(8.0))
                .border_1()
                .border_color(line)
                .overflow_hidden()
                .flex()
                .flex_col();
            if !headers.is_empty() {
                let mut hdr = div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .bg(argb_to_hsla(palette.surface_container))
                    .border_b_1()
                    .border_color(line);
                for c in 0..cols {
                    hdr = hdr.child(
                        div()
                            .flex_1()
                            .min_w(px(80.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.on_background))
                            .child(headers.get(c).cloned().unwrap_or_default()),
                    );
                }
                tbl = tbl.child(hdr);
            }
            for (r_idx, row) in rows.iter().enumerate() {
                let mut r_el = div().w_full().flex().flex_row();
                if r_idx + 1 < rows.len() {
                    r_el = r_el.border_b_1().border_color(line);
                }
                for c in 0..cols {
                    r_el = r_el.child(
                        div()
                            .flex_1()
                            .min_w(px(80.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .text_size(px(13.0))
                            .text_color(argb_to_hsla(palette.on_background))
                            .child(row.get(c).cloned().unwrap_or_default()),
                    );
                }
                tbl = tbl.child(r_el);
            }
            div()
                .w_full()
                .min_w_0()
                .overflow_x_scrollbar()
                .child(tbl)
                .into_any_element()
        }
        GestuUiNode::Chart {
            title,
            chart_type,
            labels,
            values,
            color,
            ..
        } => {
            let max_v = values.iter().copied().fold(0.0_f32, f32::max).max(0.0001);
            let bar_col = if color.is_some() {
                color_from_name(color.as_deref(), palette)
            } else {
                argb_to_hsla(palette.primary)
            };
            let kind = chart_type.as_deref().unwrap_or("bar");
            let mut col = div().w_full().min_w_0().flex().flex_col().gap(px(6.0));
            if let Some(t) = title {
                col = col.child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(t.clone()),
                );
            }
            if matches!(kind, "pie" | "donut" | "doughnut") && !values.is_empty() {
                let total: f32 = values.iter().copied().filter(|v| *v > 0.0).sum::<f32>().max(0.0001);
                let sem = GestuSemantics::for_palette(palette);
                let slice_colors = [
                    bar_col,
                    argb_to_hsla(palette.secondary),
                    argb_to_hsla(palette.tertiary),
                    argb_to_hsla(sem.status_ok),
                    argb_to_hsla(sem.status_warn),
                    argb_to_hsla(palette.error),
                ];
                let mut stacked = div()
                    .w_full()
                    .h(px(12.0))
                    .rounded(px(6.0))
                    .overflow_hidden()
                    .bg(argb_to_hsla(palette.surface_container_high))
                    .flex()
                    .flex_row();
                for (i, val) in values.iter().enumerate() {
                    let share = (*val / total).clamp(0.02, 1.0);
                    stacked = stacked.child(
                        div()
                            .h_full()
                            .w(gpui_kit::relative(share))
                            .bg(slice_colors[i % slice_colors.len()]),
                    );
                }
                col = col.child(stacked);
                for (i, val) in values.iter().enumerate() {
                    let pct = (*val / total * 100.0).clamp(0.0, 100.0);
                    let lbl = labels
                        .get(i)
                        .cloned()
                        .unwrap_or_else(|| format!("#{}", i + 1));
                    col = col.child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .text_size(px(12.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .w(px(8.0))
                                            .h(px(8.0))
                                            .rounded(px(999.0))
                                            .bg(slice_colors[i % slice_colors.len()]),
                                    )
                                    .child(
                                        div()
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(lbl),
                                    ),
                            )
                            .child(
                                div()
                                    .text_color(argb_to_hsla(palette.on_background))
                                    .child(format!("{val} ({pct:.0}%)")),
                            ),
                    );
                }
            } else if matches!(kind, "line" | "area") && !values.is_empty() {
                let mut plot = div()
                    .w_full()
                    .h(px(92.0))
                    .px(px(6.0))
                    .pt(px(8.0))
                    .pb(px(4.0))
                    .rounded(px(8.0))
                    .bg(argb_to_hsla(palette.surface_container))
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap(px(6.0));
                for (i, val) in values.iter().enumerate() {
                    let frac = (*val / max_v).clamp(0.08, 1.0);
                    let lbl = labels
                        .get(i)
                        .cloned()
                        .unwrap_or_else(|| format!("#{}", i + 1));
                    plot = plot.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .justify_end()
                            .items_center()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .w(px(8.0))
                                    .h(px(8.0))
                                    .rounded(px(999.0))
                                    .bg(bar_col),
                            )
                            .child(
                                div()
                                    .w(px(4.0))
                                    .h(gpui_kit::relative(frac * 0.65))
                                    .rounded(px(2.0))
                                    .bg(bar_col.opacity(0.45)),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(10.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(lbl),
                            ),
                    );
                }
                col = col.child(plot);
            } else {
                for (i, val) in values.iter().enumerate() {
                    let frac = (*val / max_v).clamp(0.06, 1.0);
                    let lbl = labels
                        .get(i)
                        .cloned()
                        .unwrap_or_else(|| format!("#{}", i + 1));
                    col = col.child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .text_size(px(12.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(lbl)
                                    .child(format!("{val}")),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(8.0))
                                    .rounded(px(4.0))
                                    .bg(argb_to_hsla(palette.surface_container_high))
                                    .child(
                                        div()
                                            .h_full()
                                            .w(gpui_kit::relative(frac))
                                            .rounded(px(4.0))
                                            .bg(bar_col),
                                    ),
                            ),
                    );
                }
            }
            col.into_any_element()
        }
        GestuUiNode::Button {
            label,
            variant,
            enabled,
            action,
            ..
        } => {
            let btn_id = st.alloc_id("btn");
            let mut btn = div()
                .id(btn_id)
                .px(px(14.0))
                .py(px(7.0))
                .rounded(px(9.0))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD);
            btn = match variant {
                ButtonVariantKind::Filled => btn
                    .bg(argb_to_hsla(palette.primary))
                    .text_color(argb_to_hsla(palette.on_primary))
                    .hover(|s| s.bg(argb_alpha(palette.primary, 0.86))),
                ButtonVariantKind::Tonal => btn
                    .bg(argb_to_hsla(palette.primary_container))
                    .text_color(argb_to_hsla(palette.on_primary_container))
                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high))),
                ButtonVariantKind::Outlined => btn
                    .border_1()
                    .border_color(argb_to_hsla(palette.outline))
                    .text_color(argb_to_hsla(palette.on_background))
                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high))),
                ButtonVariantKind::Text => btn
                    .text_color(argb_to_hsla(palette.primary))
                    .hover(|s| s.bg(argb_alpha(palette.primary, 0.1))),
            };
            if *enabled {
                btn = btn.cursor_pointer();
                if let Some(act) = action.clone()
                    && let Some((store, inputs, cb)) = st.action_handles()
                {
                    let ck = st.card_key.clone();
                    btn = btn.on_click(move |_, window, cx| {
                        execute_action(&act, &ck, &store, &inputs, &cb, window, cx);
                    });
                }
            } else {
                btn = btn.opacity(0.45);
            }
            btn.child(label.clone()).into_any_element()
        }
        GestuUiNode::TextInput {
            id,
            label,
            placeholder,
            value,
            ..
        } => {
            let input_key = format!("{}:{id}", st.card_key);
            let mut wrap = div().w_full().min_w_0().flex().flex_col().gap(px(4.0));
            if let Some(lbl) = label {
                wrap = wrap.child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(lbl.clone()),
                );
            }
            if let Some(ctx) = st.ui_ctx.as_deref_mut() {
                let entity = {
                    let mut map = lock_recover(&ctx.inputs);
                    map.entry(input_key)
                        .or_insert_with(|| {
                            let ph = placeholder.clone().unwrap_or_default();
                            let init = value.clone().unwrap_or_default();
                            ctx.cx.new(|cx_in| {
                                let mut s = InputState::new(ctx.window, cx_in);
                                if !ph.is_empty() {
                                    s = s.placeholder(ph);
                                }
                                if !init.is_empty() {
                                    s = s.default_value(init);
                                }
                                s
                            })
                        })
                        .clone()
                };
                wrap = wrap.child(
                    div()
                        .w_full()
                        .rounded(px(8.0))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .px(px(8.0))
                        .py(px(2.0))
                        .child(Input::new(&entity).appearance(false).bordered(false)),
                );
            } else if let Some(inputs_arc) = st.preview_inputs.clone() {
                let existing = lock_recover(&inputs_arc).get(&input_key).cloned();
                if let Some(entity) = existing {
                    wrap = wrap.child(
                        div()
                            .w_full()
                            .rounded(px(8.0))
                            .bg(argb_to_hsla(palette.surface_container))
                            .border_1()
                            .border_color(line)
                            .px(px(8.0))
                            .py(px(2.0))
                            .child(Input::new(&entity).appearance(false).bordered(false)),
                    );
                } else {
                    let el_id = st.alloc_id("preview-input");
                    let ik = input_key.clone();
                    let ph = placeholder.clone().unwrap_or_default();
                    let init = st
                        .get_value(id)
                        .or_else(|| value.clone())
                        .unwrap_or_default();
                    let display = st
                        .get_value(id)
                        .or_else(|| value.clone())
                        .or_else(|| placeholder.clone())
                        .unwrap_or_default();
                    wrap = wrap.child(
                        div()
                            .id(el_id)
                            .cursor_text()
                            .w_full()
                            .rounded(px(8.0))
                            .bg(argb_to_hsla(palette.surface_container))
                            .border_1()
                            .border_color(line)
                            .px(px(10.0))
                            .py(px(6.0))
                            .text_size(px(13.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .on_mouse_down(MouseButton::Left, move |_, window, app| {
                                let ent = app.new(|cx_in| {
                                    let mut s = InputState::new(window, cx_in);
                                    if !ph.is_empty() {
                                        s = s.placeholder(ph.clone());
                                    }
                                    if !init.is_empty() {
                                        s = s.default_value(init.clone());
                                    }
                                    s
                                });
                                let fh = ent.read(app).focus_handle(app);
                                fh.focus(window, app);
                                lock_recover(&inputs_arc).insert(ik.clone(), ent);
                                app.refresh_windows();
                            })
                            .child(display),
                    );
                }
            } else {
                wrap = wrap.child(
                    div()
                        .w_full()
                        .rounded(px(8.0))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .px(px(10.0))
                        .py(px(6.0))
                        .text_size(px(13.0))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(
                            value
                                .clone()
                                .or_else(|| placeholder.clone())
                                .unwrap_or_default(),
                        ),
                );
            }
            wrap.into_any_element()
        }
        GestuUiNode::Checkbox {
            id,
            label,
            checked,
            ..
        } => {
            let current = st.get_value(id).map(|v| v == "true").unwrap_or(*checked);
            let el_id = st.alloc_id("chk");
            let mut row = div()
                .id(el_id)
                .cursor_pointer()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .py(px(3.0))
                .child(
                    div()
                        .w(px(16.0))
                        .h(px(16.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(if current {
                            argb_to_hsla(palette.primary)
                        } else {
                            argb_to_hsla(palette.outline)
                        })
                        .when(current, |el| el.bg(argb_to_hsla(palette.primary)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(argb_to_hsla(palette.on_primary))
                        .child(if current { "✓" } else { "" }),
                )
                .child(
                    div()
                        .text_size(px(13.5))
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(label.clone()),
                );
            if let Some(store) = st.store_clone() {
                let ck = st.card_key.clone();
                let fid = id.clone();
                row = row.on_click(move |_, _, cx| {
                    let mut guard = lock_recover(&store);
                    guard
                        .card_mut(&ck)
                        .values
                        .insert(fid.clone(), (!current).to_string());
                    cx.refresh_windows();
                });
            }
            row.into_any_element()
        }
        GestuUiNode::Switch {
            id,
            label,
            checked,
            ..
        } => {
            let current = st.get_value(id).map(|v| v == "true").unwrap_or(*checked);
            let el_id = st.alloc_id("sw");
            let mut row =
                div()
                    .id(el_id)
                    .cursor_pointer()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .py(px(3.0))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .text_color(argb_to_hsla(palette.on_background))
                            .child(label.clone()),
                    )
                    .child(
                        div()
                            .w(px(34.0))
                            .h(px(20.0))
                            .rounded(px(999.0))
                            .p(px(2.0))
                            .bg(if current {
                                argb_to_hsla(palette.primary)
                            } else {
                                argb_to_hsla(palette.surface_container_highest)
                            })
                            .flex()
                            .flex_row()
                            .when(current, |el| el.justify_end())
                            .child(div().w(px(16.0)).h(px(16.0)).rounded(px(999.0)).bg(
                                if current {
                                    argb_to_hsla(palette.on_primary)
                                } else {
                                    argb_to_hsla(palette.on_surface_variant)
                                },
                            )),
                    );
            if let Some(store) = st.store_clone() {
                let ck = st.card_key.clone();
                let fid = id.clone();
                row = row.on_click(move |_, _, cx| {
                    let mut guard = lock_recover(&store);
                    guard
                        .card_mut(&ck)
                        .values
                        .insert(fid.clone(), (!current).to_string());
                    cx.refresh_windows();
                });
            }
            row.into_any_element()
        }
        GestuUiNode::Select {
            id,
            label,
            options,
            selected,
            ..
        } => {
            let current = st.get_value(id).or_else(|| selected.clone());
            let mut wrap = div().w_full().min_w_0().flex().flex_col().gap(px(6.0));
            if let Some(lbl) = label {
                wrap = wrap.child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(lbl.clone()),
                );
            }
            let mut row = div().w_full().flex().flex_row().flex_wrap().gap(px(6.0));
            for opt in options {
                let is_sel = current
                    .as_deref()
                    .is_some_and(|c| c == opt.value.as_str() || c == opt.label.as_str());
                let opt_id = st.alloc_id("sel");
                let mut pill = div()
                    .id(opt_id)
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(if is_sel {
                        argb_to_hsla(palette.primary)
                    } else {
                        line
                    })
                    .bg(if is_sel {
                        argb_to_hsla(palette.primary_container)
                    } else {
                        argb_to_hsla(palette.surface_container)
                    })
                    .text_size(px(12.5))
                    .text_color(if is_sel {
                        argb_to_hsla(palette.on_primary_container)
                    } else {
                        argb_to_hsla(palette.on_background)
                    })
                    .child(opt.label.clone());
                if let Some(store) = st.store_clone() {
                    let ck = st.card_key.clone();
                    let fid = id.clone();
                    let val = opt.value.clone();
                    pill = pill.on_click(move |_, _, cx| {
                        lock_recover(&store)
                            .card_mut(&ck)
                            .values
                            .insert(fid.clone(), val.clone());
                        cx.refresh_windows();
                    });
                }
                row = row.child(pill);
            }
            wrap.child(row).into_any_element()
        }
        GestuUiNode::ChipGroup {
            id,
            label,
            chips,
            selected,
            multi,
            selectable,
            ..
        } => {
            let cur_single = st
                .get_value(id)
                .or_else(|| selected.first().cloned());
            let cur_multi = st
                .get_multi(id)
                .unwrap_or_else(|| selected.clone());
            let mut wrap = div().w_full().min_w_0().flex().flex_col().gap(px(6.0));
            if let Some(lbl) = label {
                wrap = wrap.child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(lbl.clone()),
                );
            }
            let mut row = div().w_full().flex().flex_row().flex_wrap().gap(px(6.0));
            for chip in chips {
                let is_sel = if !selectable {
                    false
                } else if *multi {
                    cur_multi
                        .iter()
                        .any(|v| v == &chip.value || v == &chip.label)
                } else {
                    cur_single
                        .as_deref()
                        .is_some_and(|v| v == chip.value.as_str() || v == chip.label.as_str())
                };
                let chip_id = st.alloc_id("chip");
                let mut el = div()
                    .id(chip_id)
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(if is_sel {
                        argb_to_hsla(palette.primary)
                    } else {
                        line
                    })
                    .bg(if is_sel {
                        argb_to_hsla(palette.primary_container)
                    } else {
                        argb_to_hsla(palette.surface_container)
                    })
                    .text_size(px(12.0))
                    .text_color(if is_sel {
                        argb_to_hsla(palette.on_primary_container)
                    } else {
                        argb_to_hsla(palette.on_background)
                    })
                    .child(chip.label.clone());
                if *selectable {
                    el = el.cursor_pointer();
                    if let Some(store) = st.store_clone() {
                        let ck = st.card_key.clone();
                        let fid = id.clone();
                        let val = chip.value.clone();
                        let is_multi = *multi;
                        let seed = selected.clone();
                        el = el.on_click(move |_, _, cx| {
                            let mut guard = lock_recover(&store);
                            let c = guard.card_mut(&ck);
                            if is_multi {
                                let list = c
                                    .multi_values
                                    .entry(fid.clone())
                                    .or_insert_with(|| seed.clone());
                                if let Some(pos) = list.iter().position(|x| x == &val) {
                                    list.remove(pos);
                                } else {
                                    list.push(val.clone());
                                }
                            } else {
                                c.values.insert(fid.clone(), val.clone());
                            }
                            cx.refresh_windows();
                        });
                    }
                }
                row = row.child(el);
            }
            wrap.child(row).into_any_element()
        }
        GestuUiNode::Choice {
            id,
            label,
            options,
            selected,
            confirm_label,
            action,
            ..
        } => {
            let current = st.get_multi(id).unwrap_or_else(|| selected.clone());
            let mut wrap = div().w_full().min_w_0().flex().flex_col().gap(px(8.0));
            if let Some(lbl) = label {
                wrap = wrap.child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(lbl.clone()),
                );
            }
            for opt in options {
                let is_sel = current.iter().any(|v| v == &opt.value);
                let opt_id = st.alloc_id("choice-opt");
                let mut row = div()
                    .id(opt_id)
                    .cursor_pointer()
                    .w_full()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(if is_sel {
                        argb_to_hsla(palette.primary)
                    } else {
                        line
                    })
                    .bg(if is_sel {
                        argb_alpha(palette.primary_container, 0.7)
                    } else {
                        argb_to_hsla(palette.surface_container)
                    })
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w(px(16.0))
                            .h(px(16.0))
                            .mt(px(2.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(if is_sel {
                                argb_to_hsla(palette.primary)
                            } else {
                                argb_to_hsla(palette.outline)
                            })
                            .when(is_sel, |el| el.bg(argb_to_hsla(palette.primary)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(argb_to_hsla(palette.on_primary))
                            .child(if is_sel { "✓" } else { "" }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(argb_to_hsla(palette.on_background))
                                    .child(opt.label.clone()),
                            )
                            .when_some(opt.detail.clone(), |el, d| {
                                el.child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(d),
                                )
                            }),
                    );
                if let Some(store) = st.store_clone() {
                    let ck = st.card_key.clone();
                    let fid = id.clone();
                    let val = opt.value.clone();
                    let seed = selected.clone();
                    row = row.on_click(move |_, _, cx| {
                        let mut guard = lock_recover(&store);
                        let c = guard.card_mut(&ck);
                        let list = c
                            .multi_values
                            .entry(fid.clone())
                            .or_insert_with(|| seed.clone());
                        if let Some(pos) = list.iter().position(|x| x == &val) {
                            list.remove(pos);
                        } else {
                            list.push(val.clone());
                        }
                        cx.refresh_windows();
                    });
                }
                wrap = wrap.child(row);
            }
            let confirm_id = st.alloc_id("choice-confirm");
            let act = resolve_choice_action(id, action.as_ref());
            let mut confirm_btn = div()
                .id(confirm_id)
                .cursor_pointer()
                .px(px(14.0))
                .py(px(7.0))
                .rounded(px(9.0))
                .bg(argb_to_hsla(palette.primary))
                .hover(|s| s.bg(argb_alpha(palette.primary, 0.86)))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_primary))
                .child(confirm_label.clone().unwrap_or_else(|| "Confirm".into()));
            if let Some((store, inputs, cb)) = st.action_handles() {
                let ck = st.card_key.clone();
                let fid = id.clone();
                let seed = selected.clone();
                confirm_btn = confirm_btn.on_click(move |_, window, cx| {
                    {
                        let mut guard = lock_recover(&store);
                        guard
                            .card_mut(&ck)
                            .multi_values
                            .entry(fid.clone())
                            .or_insert_with(|| seed.clone());
                    }
                    execute_action(&act, &ck, &store, &inputs, &cb, window, cx);
                });
            }
            wrap.child(div().flex().flex_row().child(confirm_btn))
                .into_any_element()
        }
        GestuUiNode::Slider {
            id,
            label,
            value,
            min,
            max,
            step,
            ..
        } => {
            let current = st
                .get_value(id)
                .and_then(|v| v.parse::<f32>().ok())
                .unwrap_or(*value)
                .clamp(*min, *max);
            let frac = if *max > *min {
                ((current - *min) / (*max - *min)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let dec_id = st.alloc_id("sl-dec");
            let inc_id = st.alloc_id("sl-inc");
            let mut dec = div()
                .id(dec_id)
                .cursor_pointer()
                .px(px(8.0))
                .py(px(2.0))
                .rounded(px(6.0))
                .bg(argb_to_hsla(palette.surface_container_high))
                .text_size(px(13.0))
                .child("−");
            let mut inc = div()
                .id(inc_id)
                .cursor_pointer()
                .px(px(8.0))
                .py(px(2.0))
                .rounded(px(6.0))
                .bg(argb_to_hsla(palette.surface_container_high))
                .text_size(px(13.0))
                .child("+");
            if let Some(store) = st.store_clone() {
                let s1 = store.clone();
                let ck1 = st.card_key.clone();
                let f1 = id.clone();
                let next_down = (current - *step).clamp(*min, *max);
                dec = dec.on_click(move |_, _, cx| {
                    lock_recover(&s1)
                        .card_mut(&ck1)
                        .values
                        .insert(f1.clone(), format_calc(next_down as f64));
                    cx.refresh_windows();
                });
                let s2 = store;
                let ck2 = st.card_key.clone();
                let f2 = id.clone();
                let next_up = (current + *step).clamp(*min, *max);
                inc = inc.on_click(move |_, _, cx| {
                    lock_recover(&s2)
                        .card_mut(&ck2)
                        .values
                        .insert(f2.clone(), format_calc(next_up as f64));
                    cx.refresh_windows();
                });
            }
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .text_size(px(12.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(label.clone().unwrap_or_else(|| id.clone()))
                        .child(format!("{current:.1}")),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(dec)
                        .child(
                            div()
                                .flex_1()
                                .h(px(6.0))
                                .rounded(px(999.0))
                                .bg(argb_to_hsla(palette.surface_container_high))
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui_kit::relative(frac))
                                        .rounded(px(999.0))
                                        .bg(argb_to_hsla(palette.primary)),
                                ),
                        )
                        .child(inc),
                )
                .into_any_element()
        }
        GestuUiNode::Tabs {
            id,
            tabs,
            selected_index,
            ..
        } => {
            if tabs.is_empty() {
                return div().into_any_element();
            }
            let tab_key = id.clone().unwrap_or_else(|| format!("tabs-{}", st.next_id));
            let active = st
                .store_clone()
                .and_then(|store| {
                    lock_recover(&store)
                        .card(&st.card_key)
                        .and_then(|c| c.active_tabs.get(&tab_key).copied())
                })
                .unwrap_or(*selected_index)
                .min(tabs.len() - 1);

            let mut header = div().w_full().flex().flex_row().flex_wrap().gap(px(6.0));
            for (idx, t) in tabs.iter().enumerate() {
                let is_act = idx == active;
                let tid = st.alloc_id("tab");
                let mut pill = div()
                    .id(tid)
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(8.0))
                    .bg(if is_act {
                        argb_to_hsla(palette.primary_container)
                    } else {
                        argb_to_hsla(palette.surface_container)
                    })
                    .text_size(px(12.5))
                    .font_weight(if is_act {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if is_act {
                        argb_to_hsla(palette.on_primary_container)
                    } else {
                        argb_to_hsla(palette.on_surface_variant)
                    })
                    .child(t.label.clone());
                if let Some(store) = st.store_clone() {
                    let ck = st.card_key.clone();
                    let tk = tab_key.clone();
                    pill = pill.on_click(move |_, _, cx| {
                        lock_recover(&store)
                            .card_mut(&ck)
                            .active_tabs
                            .insert(tk.clone(), idx);
                        cx.refresh_windows();
                    });
                }
                header = header.child(pill);
            }
            let mut body = div().w_full().flex().flex_col().gap(px(8.0));
            for ch in &tabs[active].children {
                body = body.child(render_node(ch, st));
            }
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(header)
                .child(body)
                .into_any_element()
        }
        GestuUiNode::Image {
            svg, alt, height, ..
        } => {
            let art = svg.as_deref().and_then(crate::svg_art::sanitize);
            match art {
                Some(art) => {
                    let image = crate::svg_art::art_image(&art);
                    let h = height
                        .unwrap_or(560.0 / art.aspect_ratio)
                        .clamp(80.0, 420.0);
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div().w_full().rounded(px(10.0)).overflow_hidden().child(
                                gpui_kit::img(gpui_kit::ImageSource::Image(image))
                                    .w_full()
                                    .h(px(h))
                                    .object_fit(gpui_kit::ObjectFit::Contain),
                            ),
                        )
                        .when_some(alt.clone().or(art.title.clone()), |el, cap| {
                            el.child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(cap),
                            )
                        })
                        .into_any_element()
                }
                // A generated image or remote picture is not fetched here; its caption stands in.
                None => div()
                    .w_full()
                    .h(px(height.unwrap_or(120.0).clamp(60.0, 240.0)))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(line)
                    .bg(argb_alpha(palette.primary, 0.06))
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(px(12.0))
                    .text_size(px(12.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(alt.clone().unwrap_or_else(|| "Illustration".into()))
                    .into_any_element(),
            }
        }
        GestuUiNode::Icon {
            name, size, color, ..
        } => div()
            .text_size(px(*size))
            .line_height(px(*size * 1.2))
            .text_color(color_from_name(color.as_deref(), palette))
            .child(icon_glyph(name))
            .into_any_element(),
        GestuUiNode::Avatar { name, size, .. } => {
            let initials: String = name
                .split_whitespace()
                .filter_map(|w| w.chars().next())
                .take(2)
                .collect::<String>()
                .to_uppercase();
            div()
                .flex_shrink_0()
                .w(px(*size))
                .h(px(*size))
                .rounded(px(999.0))
                .bg(argb_to_hsla(palette.primary_container))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(*size * 0.4))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_primary_container))
                .child(if initials.is_empty() {
                    "?".to_string()
                } else {
                    initials
                })
                .into_any_element()
        }
        GestuUiNode::Countdown {
            id,
            seconds,
            label,
            action,
            ..
        } => {
            let key = format!(
                "{}:{}",
                st.card_key,
                id.clone().unwrap_or_else(|| "countdown".into())
            );
            let remaining = countdown_remaining(&key, *seconds);
            if let Some(ctx) = st.ui_ctx.as_deref_mut() {
                if remaining > 0 {
                    // Deduplicate 1s refresh timers per countdown instance so scrolling/typing
                    // never spawns overlapping detached timers on every GPUI render frame.
                    if try_schedule_countdown_tick(&key) {
                        let tick_key = key.clone();
                        ctx.cx
                            .spawn(async move |cx| {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_millis(1000))
                                    .await;
                                finish_countdown_tick(&tick_key);
                                let _ = cx.update(|cx| cx.refresh_windows());
                            })
                            .detach();
                    }
                } else if let Some(act) = action
                    && countdown_fire_once(&key)
                {
                    execute_action(
                        act,
                        &st.card_key.clone(),
                        &ctx.store.clone(),
                        &ctx.inputs.clone(),
                        &ctx.on_callback.clone(),
                        ctx.window,
                        ctx.cx,
                    );
                }
            }
            let mm = remaining / 60;
            let ss = remaining % 60;
            div()
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .font_family("JetBrains Mono")
                        .text_size(px(20.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if remaining == 0 {
                            argb_to_hsla(palette.error)
                        } else {
                            argb_to_hsla(palette.primary)
                        })
                        .child(format!("{mm:02}:{ss:02}")),
                )
                .when_some(label.clone(), |el, l| {
                    el.child(
                        div()
                            .text_size(px(12.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(l),
                    )
                })
                .into_any_element()
        }
        GestuUiNode::Accordion {
            id,
            title,
            children,
            expanded,
            ..
        } => {
            let acc_key = id.clone().unwrap_or_else(|| format!("acc-{title}"));
            let is_open = st
                .store_clone()
                .and_then(|store| {
                    lock_recover(&store)
                        .card(&st.card_key)
                        .and_then(|c| c.accordion_open.get(&acc_key).copied())
                })
                .unwrap_or(*expanded);
            let hdr_id = st.alloc_id("acc");
            let mut hdr = div()
                .id(hdr_id)
                .cursor_pointer()
                .w_full()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(argb_to_hsla(palette.on_background))
                .child(title.clone())
                .child(if is_open { "▴" } else { "▾" });
            if let Some(store) = st.store_clone() {
                let ck = st.card_key.clone();
                let ak = acc_key.clone();
                hdr = hdr.on_click(move |_, _, cx| {
                    lock_recover(&store)
                        .card_mut(&ck)
                        .accordion_open
                        .insert(ak.clone(), !is_open);
                    cx.refresh_windows();
                });
            }
            let mut wrap = div().w_full().flex().flex_col().gap(px(6.0)).child(hdr);
            if is_open {
                let mut body = div().w_full().pl(px(10.0)).flex().flex_col().gap(px(6.0));
                for ch in children {
                    body = body.child(render_node(ch, st));
                }
                wrap = wrap.child(body);
            }
            wrap.into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_complex_interactive_card_tree() {
        let json = r#"{
            "type": "card",
            "title": "Deploy Check",
            "children": [
                {"type": "heading", "text": "Environment", "level": 2},
                {"type": "row", "children": [
                    {"type": "stat", "label": "Pass Rate", "value": "99.4%"},
                    {"type": "badge", "value": "Ready", "color": "success"}
                ]},
                {"type": "key_value", "key": "Branch", "value": "main"},
                {"type": "progress", "label": "Build", "value": 85},
                {"type": "text_input", "id": "note", "label": "Release note", "placeholder": "v2.6"},
                {"type": "checkbox", "id": "dry_run", "label": "Dry run", "checked": true},
                {"type": "select", "id": "env", "options": ["staging", "prod"], "selected": "staging"},
                {"type": "button", "label": "Ship", "action": {
                    "type": "callback",
                    "event": "deploy",
                    "collectFrom": ["note", "dry_run", "env"]
                }}
            ]
        }"#;
        let node = parse_gestu_ui(json).expect("should parse");
        let GestuUiNode::Card {
            title, children, ..
        } = node
        else {
            panic!("expected card");
        };
        assert_eq!(title.as_deref(), Some("Deploy Check"));
        assert_eq!(children.len(), 8);
        assert!(matches!(
            &children[3],
            GestuUiNode::Progress { value: Some(v), .. } if (*v - 0.85).abs() < 0.01
        ));
        assert!(matches!(
            &children[7],
            GestuUiNode::Button {
                action: Some(UiAction::Callback { event, collect_from, .. }),
                ..
            } if event == "deploy" && collect_from.len() == 3
        ));
    }

    #[test]
    fn parses_ndjson_and_gracefully_rejects_partial_streaming_json() {
        let ndjson = "{\"type\":\"text\",\"value\":\"Line 1\"}\n{\"type\":\"divider\"}\n{\"type\":\"badge\",\"value\":\"OK\"}";
        let parsed = parse_gestu_ui(ndjson).expect("ndjson should parse");
        let GestuUiNode::Column { children, .. } = parsed else {
            panic!("expected column wrapper for ndjson");
        };
        assert_eq!(children.len(), 3);

        // Incomplete streaming JSON must return None so renderer falls back to formatted code card
        assert!(parse_gestu_ui("{\"type\":\"card\",\"children\":[{\"type\":\"text\"").is_none());
    }

    #[test]
    fn form_store_collects_requested_and_live_values() {
        let mut store = DynamicUiStore::default();
        let card = store.card_mut("msg-1-dui-0");
        card.values.insert("env".into(), "prod".into());
        card.multi_values
            .insert("tags".into(), vec!["fast".into(), "safe".into()]);

        let mut live = HashMap::new();
        live.insert("msg-1-dui-0:note".into(), "ship it".into());

        let collected = store.collect_form_values(
            "msg-1-dui-0",
            Some(&["env".into(), "note".into(), "tags".into()]),
            &live,
        );
        assert_eq!(collected.get("env").map(String::as_str), Some("prod"));
        assert_eq!(collected.get("note").map(String::as_str), Some("ship it"));
        assert_eq!(
            collected.get("tags").map(String::as_str),
            Some("fast, safe")
        );
    }

    #[test]
    fn local_calc_formulas_evaluate_over_fields() {
        let mut vars = HashMap::new();
        vars.insert("price".to_string(), "$1,200".to_string());
        vars.insert("qty".to_string(), "3".to_string());
        assert_eq!(
            eval_formula("price * qty * 1.13", &vars).map(|v| v.round()),
            Some(4068.0)
        );
        assert_eq!(eval_formula("max(qty, 10) - (2 + 3)", &vars), Some(5.0));
        assert_eq!(eval_formula("round(10 / 3)", &vars), Some(3.0));
        assert_eq!(eval_formula("qty / 0", &vars), None);
        assert_eq!(eval_formula("unknown + 1", &vars), None);
        assert_eq!(eval_formula("1 +", &vars), None);
        assert_eq!(format_calc(4.5), "4.5");
        assert_eq!(format_calc(12.0), "12");
    }

    #[test]
    fn parses_image_icon_avatar_and_countdown_nodes() {
        let ui = parse_gestu_ui(r##"{"type":"column","children":[
            {"type":"image","svg":"<svg viewBox=\"0 0 4 2\"><rect width=\"4\" height=\"2\"/></svg>","alt":"A box"},
            {"type":"icon","name":"rocket"},
            {"type":"avatar","name":"Ada Lovelace"},
            {"type":"countdown","seconds":90,"label":"Left"},
            {"type":"button","label":"Calc","action":{"type":"local_calc","targetId":"total","formula":"a+b"}}
        ]}"##).expect("parses");
        let GestuUiNode::Column { children, .. } = ui else {
            panic!("column")
        };
        assert!(matches!(
            &children[0],
            GestuUiNode::Image { svg: Some(_), .. }
        ));
        assert!(matches!(&children[1], GestuUiNode::Icon { .. }));
        assert!(matches!(&children[2], GestuUiNode::Avatar { .. }));
        assert!(matches!(
            &children[3],
            GestuUiNode::Countdown { seconds: 90, .. }
        ));
        assert_eq!(icon_glyph("rocket"), "🚀");
        assert_eq!(icon_glyph("🗺️"), "🗺️");
    }

    #[test]
    fn extracts_title_from_card_heading_or_fallback() {
        let card =
            parse_gestu_ui(r#"{"type":"card","title":"Budget Tracker","children":[]}"#).unwrap();
        assert_eq!(extract_node_title(&card), "Budget Tracker");

        let heading = parse_gestu_ui(
            r#"{"type":"column","children":[{"type":"heading","text":"Sprint Board"}]}"#,
        )
        .unwrap();
        assert_eq!(extract_node_title(&heading), "Sprint Board");

        let bare = parse_gestu_ui(r#"{"type":"divider"}"#).unwrap();
        assert_eq!(extract_node_title(&bare), "Interactive Card");
    }

    #[test]
    fn repairs_live_trace_malformed_json_typos() {
        // 1. Extra trailing `]}` from live trace 12-15 L116 (`...}]}]}]}`)
        let extra_closers = r#"{"type":"column","children":[{"type":"card","children":[{"type":"text","value":"Pick toolchain","style":"title"},{"type":"choice","id":"linux_toolchain","label":"Pick","options":[{"label":"Rust","value":"rust"}]}]}]}]}"#;
        let parsed = parse_gestu_ui(extra_closers).expect("should repair extra trailing ]}");
        assert!(matches!(parsed, GestuUiNode::Column { .. }));

        // 2. Missing closing `]` before `}` from live trace 12-23 L96
        let missing_bracket = r#"{
          "type": "column",
          "children": [
            {
              "type": "card",
              "children": [
                {
                  "type": "choice",
                  "id": "focus",
                  "label": "Pick one",
                  "options": [
                    {"label": "Governments", "value": "governments"},
                    {"label": "Businesses", "value": "businesses"}
                }
              ]
            }
          ]
        }"#;
        let parsed_l96 =
            parse_gestu_ui(missing_bracket).expect("should repair missing ] before }");
        assert!(matches!(parsed_l96, GestuUiNode::Column { .. }));

        // 3. Stray duplicate quote before key `" "'label'":` from live trace 12-23 L104
        let stray_quote = r#"{
          "type": "choice",
          "id": "first-client",
          "options": [
            {"label": "Startups", "value": "startups"},
            {" "'label'": "Service firms", "value": "service-firms"}
          ]
        }"#;
        let parsed_l104 =
            parse_gestu_ui(stray_quote).expect("should repair stray duplicate quote key");
        let GestuUiNode::Choice { options, .. } = parsed_l104 else {
            panic!("expected choice");
        };
        assert_eq!(options.len(), 2);
        assert_eq!(options[1].label, "Service firms");

        // 4. Trailing commas, // line comments, /* block */ comments, literal newline in string
        let messy = "```json\n// header comment\n{\n  /* block comment */\n  \"type\": \"card\",\n  \"title\": \"Notes\",\n  \"children\": [\n    {\"type\": \"text\", \"value\": \"Line 1\nLine 2\",},\n  ],\n}\n```";
        let parsed_messy = parse_gestu_ui(messy).expect("should repair comments/commas/fence/newlines");
        let GestuUiNode::Card { children, .. } = parsed_messy else {
            panic!("expected card");
        };
        assert!(matches!(
            &children[0],
            GestuUiNode::Text { value, .. } if value == "Line 1\nLine 2"
        ));

        // 5. Smart/curly quotes as delimiters AND preserved inside prose strings
        let curly = "{“type”: “text”, “value”: “Hello world”}";
        assert!(matches!(
            parse_gestu_ui(curly),
            Some(GestuUiNode::Text { value, .. }) if value == "Hello world"
        ));
        let prose_curly = "{\"type\": \"text\", \"value\": \"He said “hello” — it’s fine\"}";
        assert!(matches!(
            parse_gestu_ui(prose_curly),
            Some(GestuUiNode::Text { value, .. }) if value == "He said “hello” — it’s fine"
        ));

        // 6. Missing final `}` at EOF after closed array: recovered on finished parse,
        //    but NOT prematurely accepted mid-stream.
        let missing_eof_brace = r#"{"type":"card","children":[{"type":"text","value":"hi"}]"#;
        assert!(parse_gestu_ui(missing_eof_brace).is_some());
        assert!(parse_ui_with_diagnostics_streaming(missing_eof_brace).node.is_none());

        // 7. Unparseable garbage returns structured diagnostic error.
        let bad = parse_ui_with_diagnostics("{bad json");
        assert!(bad.node.is_none());
        assert!(bad.error.as_deref().is_some_and(|e| e.contains("JSON syntax error")));
    }

    #[test]
    fn parses_wrapper_shapes_type_aliases_and_unknown_node_fallbacks() {
        // Root array wraps into Column
        let arr = r#"[{"type":"text","value":"One"},{"type":"divider"}]"#;
        let GestuUiNode::Column { children, .. } = parse_gestu_ui(arr).expect("root array") else {
            panic!("expected column");
        };
        assert_eq!(children.len(), 2);

        // Wrapper objects: {"components": [...]} and {"ui": {...}} and {"card": {...}}
        let comp_wrap = r#"{"components":[{"component":"text","value":"Hi"}]}"#;
        assert!(matches!(
            parse_gestu_ui(comp_wrap),
            Some(GestuUiNode::Column { children, .. }) if children.len() == 1
        ));
        let ui_wrap = r#"{"ui":{"kind":"card","title":"Wrapped","children":[]}}"#;
        assert!(matches!(
            parse_gestu_ui(ui_wrap),
            Some(GestuUiNode::Card { title: Some(t), .. }) if t == "Wrapped"
        ));
        let card_wrap = r#"{"card":{"title":"CardWrap","children":[{"node":"divider"}]}}"#;
        assert!(matches!(
            parse_gestu_ui(card_wrap),
            Some(GestuUiNode::Card { title: Some(t), children, .. }) if t == "CardWrap" && children.len() == 1
        ));

        // Live trace 12-19 L43: `"type": "rows"` must preserve all 4 child alerts!
        let rows_card = r#"{"type":"card","children":[{"type":"rows","children":[
            {"type":"alert","severity":"warning","message":"A1"},
            {"type":"alert","severity":"warning","message":"A2"},
            {"type":"alert","severity":"info","message":"A3"},
            {"type":"alert","severity":"info","message":"A4"}
        ]}]}"#;
        let GestuUiNode::Card { children, .. } = parse_gestu_ui(rows_card).expect("rows alias")
        else {
            panic!("expected card");
        };
        let GestuUiNode::Column {
            children: alerts, ..
        } = &children[0]
        else {
            panic!("expected rows -> column");
        };
        assert_eq!(alerts.len(), 4);

        // Unknown container type unwraps into Column + pushes warning; unknown leaf renders as Text + pushes warning
        let unknown = r#"{"type":"timeline_box","children":[{"type":"weird_leaf","label":"Kept!"}]}"#;
        let diag = parse_ui_with_diagnostics(unknown);
        let GestuUiNode::Column { children, .. } = diag.node.expect("unknown container unwrapped")
        else {
            panic!("expected column");
        };
        assert!(matches!(
            &children[0],
            GestuUiNode::Text { value, .. } if value == "Kept!"
        ));
        assert!(diag.warnings.iter().any(|w| w.contains("timeline_box")));
        assert!(diag.warnings.iter().any(|w| w.contains("weird_leaf")));
    }

    #[test]
    fn coerces_stringified_props_and_common_shapes() {
        let json = r#"{
          "type": "column",
          "children": [
            {"type": "grid", "columns": "3", "children": [
              {"type": "heading", "text": "Title", "level": "1"},
              {"type": "progress", "value": "75%", "label": "Done"},
              {"type": "progress", "value": "1%", "label": "Tiny"}
            ]},
            {"type": "slider", "id": "rate", "min": "0", "max": "10", "step": "0.5", "value": "4.5"},
            {"type": "checkbox", "id": "agree", "label": "Agree", "checked": "true"},
            {"type": "switch", "id": "dark", "label": "Dark", "checked": "yes"},
            {"type": "text", "value": "Styled", "bold": "true", "italic": "1"},
            {"type": "accordion", "title": "More", "expanded": "true", "children": []},
            {"type": "button", "label": "Disabled", "enabled": "false"},
            {"type": "countdown", "seconds": "120"},
            {"type": "select", "id": "tier", "options": [{"label": "Pro Plan", "value": "pro"}, "free"], "selected": "pro"},
            {"type": "table", "columns": ["Name", "Score"], "rows": [{"Name": "Ada", "Score": 99}, {"name": "Bob", "score": 88}]},
            {"type": "list", "items": [{"label": "First"}, {"text": "Second"}]},
            {"type": "choice", "id": "pick", "selected": "a", "options": ["a", "b"]},
            {"type": "chip_group", "id": "tags", "label": "Topics", "selected": "rust", "chips": ["rust", "gpui"]},
            {"type": "chart", "title": "Sales", "chartType": "pie", "data": [{"label": "Q1", "value": "40"}, {"label": "Q2", "value": 60}]},
            {"type": "image", "src": "<svg viewBox='0 0 10 10'><circle cx='5' cy='5' r='4'/></svg>", "height": "120"},
            {"type": "column", "id": "secret", "hidden": "true", "children": []}
          ]
        }"#;
        let GestuUiNode::Column { children, .. } = parse_gestu_ui(json).expect("coercions parse")
        else {
            panic!("expected column");
        };
        // Grid + Heading + Progress ("75%" -> 0.75, "1%" -> 0.01)
        let GestuUiNode::Grid {
            columns,
            children: gch,
            ..
        } = &children[0]
        else {
            panic!("grid");
        };
        assert_eq!(*columns, 3);
        assert!(matches!(&gch[0], GestuUiNode::Heading { level: 1, .. }));
        assert!(matches!(&gch[1], GestuUiNode::Progress { value: Some(v), .. } if (*v - 0.75).abs() < 0.001));
        assert!(matches!(&gch[2], GestuUiNode::Progress { value: Some(v), .. } if (*v - 0.01).abs() < 0.001));

        // Slider, Checkbox, Switch, Text, Accordion, Button, Countdown
        assert!(matches!(&children[1], GestuUiNode::Slider { value, min, max, step, .. } if (*value - 4.5).abs() < 0.01 && *min == 0.0 && *max == 10.0 && (*step - 0.5).abs() < 0.01));
        assert!(matches!(&children[2], GestuUiNode::Checkbox { checked: true, .. }));
        assert!(matches!(&children[3], GestuUiNode::Switch { checked: true, .. }));
        assert!(matches!(&children[4], GestuUiNode::Text { bold: true, italic: true, .. }));
        assert!(matches!(&children[5], GestuUiNode::Accordion { expanded: true, .. }));
        assert!(matches!(&children[6], GestuUiNode::Button { enabled: false, .. }));
        assert!(matches!(&children[7], GestuUiNode::Countdown { seconds: 120, .. }));

        // Select object options
        let GestuUiNode::Select { options, .. } = &children[8] else {
            panic!("select");
        };
        assert_eq!(options[0].label, "Pro Plan");
        assert_eq!(options[0].value, "pro");
        assert_eq!(options[1].label, "free");

        // Table columns alias + object rows
        let GestuUiNode::Table { headers, rows, .. } = &children[9] else {
            panic!("table");
        };
        assert_eq!(headers, &vec!["Name".to_string(), "Score".to_string()]);
        assert_eq!(rows[0], vec!["Ada".to_string(), "99".to_string()]);
        assert_eq!(rows[1], vec!["Bob".to_string(), "88".to_string()]);

        // List untyped object items
        let GestuUiNode::List { items, .. } = &children[10] else {
            panic!("list");
        };
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[0], GestuUiNode::Text { value, .. } if value == "First"));

        // Choice single-string selected
        assert!(matches!(&children[11], GestuUiNode::Choice { selected, .. } if selected == &vec!["a".to_string()]));

        // ChipGroup label + selected
        assert!(matches!(&children[12], GestuUiNode::ChipGroup { label: Some(l), selected, .. } if l == "Topics" && selected == &vec!["rust".to_string()]));

        // Chart data array + chartType
        let GestuUiNode::Chart {
            chart_type,
            labels,
            values,
            ..
        } = &children[13]
        else {
            panic!("chart");
        };
        assert_eq!(chart_type.as_deref(), Some("pie"));
        assert_eq!(labels, &vec!["Q1".to_string(), "Q2".to_string()]);
        assert_eq!(values, &vec![40.0, 60.0]);

        // Image svg from src + stringified height
        assert!(matches!(&children[14], GestuUiNode::Image { svg: Some(_), height: Some(h), .. } if (*h - 120.0).abs() < 0.01));

        // Initial hidden flag
        assert!(children[15].is_initially_hidden());

        // Icon aliases & kebab-case
        for name in [
            "arrow-right",
            "check-circle",
            "email",
            "mail",
            "user",
            "person",
            "heart",
            "clock",
            "time",
            "fire",
            "flame",
            "globe",
            "folder",
            "file",
            "trash",
            "delete",
            "plus",
            "add",
            "minus",
            "dollar",
            "percent",
        ] {
            assert_ne!(icon_glyph(name), "•", "icon `{name}` should map to a glyph");
        }

        // Hex & semantic colors
        assert_eq!(parse_css_hex_argb("#0f8"), Some(0xFF00_FF88));
        assert_eq!(parse_css_hex_argb("#123456"), Some(0xFF12_3456));
        let pal = crate::theme::GestuPalette {
            dark: true,
            primary: 0xFFFF_AA00,
            on_primary: 0xFF00_0000,
            primary_container: 0xFF33_2200,
            on_primary_container: 0xFFFF_EECC,
            secondary: 0xFF00_AAFF,
            on_secondary: 0xFF00_0000,
            secondary_container: 0xFF00_2233,
            on_secondary_container: 0xFFCC_EEFF,
            tertiary: 0xFF44_CC88,
            on_tertiary: 0xFF00_0000,
            tertiary_container: 0xFF11_3322,
            on_tertiary_container: 0xFFCC_FFDD,
            background: 0xFF11_1111,
            on_background: 0xFFEE_EEEE,
            surface_variant: 0xFF22_2222,
            surface_bright: 0xFF33_3333,
            surface_container_lowest: 0xFF0A_0A0A,
            surface_container_low: 0xFF15_1515,
            surface_container: 0xFF1C_1C1C,
            surface_container_high: 0xFF24_2424,
            surface_container_highest: 0xFF2D_2D2D,
            on_surface_variant: 0xFFAA_AAAA,
            outline: 0xFF55_5555,
            outline_variant: 0xFF33_3333,
            error: 0xFFFF_4444,
            on_error: 0xFF00_0000,
            error_container: 0xFF44_1111,
            on_error_container: 0xFFFF_CCCC,
        };
        assert_eq!(color_from_name(Some("#ff0000"), &pal), argb_to_hsla(0xFFFF_0000));
        assert_ne!(
            color_from_name(Some("success"), &pal),
            argb_to_hsla(pal.on_background)
        );
        assert_ne!(
            color_from_name(Some("warning"), &pal),
            argb_to_hsla(pal.on_background)
        );
    }

    #[test]
    fn seeds_defaults_for_calc_callbacks_and_initial_hidden_nodes() {
        let json = r#"{
          "type": "card",
          "children": [
            {"type": "text_input", "id": "bill", "value": "120"},
            {"type": "slider", "id": "tip", "value": 20, "min": 0, "max": 30, "step": 1},
            {"type": "checkbox", "id": "split", "label": "Split", "checked": true},
            {"type": "switch", "id": "round_up", "label": "Round", "checked": false},
            {"type": "select", "id": "currency", "options": [{"label": "USD", "value": "usd"}], "selected": "USD"},
            {"type": "column", "id": "answer", "hidden": true, "children": [
              {"type": "text", "value": "42"}
            ]}
          ]
        }"#;
        let node = parse_gestu_ui(json).expect("parses");
        let mut store = DynamicUiStore::default();
        seed_card_defaults(&node, &mut store, "card-1");

        let card = store.card("card-1").expect("card seeded");
        assert_eq!(card.values.get("bill").map(String::as_str), Some("120"));
        assert_eq!(card.values.get("tip").map(String::as_str), Some("20"));
        assert_eq!(card.values.get("split").map(String::as_str), Some("true"));
        assert_eq!(card.values.get("round_up").map(String::as_str), Some("false"));
        assert_eq!(card.values.get("currency").map(String::as_str), Some("usd"));
        assert!(card.hidden_ids.contains("answer"));

        // Local calc works immediately on seeded defaults without touching controls
        assert_eq!(eval_formula("bill * tip / 100", &card.values), Some(24.0));

        // User edits and toggles are NOT overwritten on subsequent renders
        {
            let cm = store.card_mut("card-1");
            cm.values.insert("tip".into(), "25".into());
            cm.hidden_ids.remove("answer");
        }
        seed_card_defaults(&node, &mut store, "card-1");
        let card2 = store.card("card-1").unwrap();
        assert_eq!(card2.values.get("tip").map(String::as_str), Some("25"));
        assert!(
            !card2.hidden_ids.contains("answer"),
            "toggled-open node must stay visible on re-render"
        );
    }

    #[test]
    fn choice_default_event_self_collection_and_countdown_dedup() {
        // Default action when none specified: event = "choice_confirm", id in data & collect_from
        let def = resolve_choice_action("focus", None);
        let UiAction::Callback {
            event,
            data,
            collect_from,
        } = def
        else {
            panic!("expected callback");
        };
        assert_eq!(event, "choice_confirm");
        assert_eq!(data.get("id").map(String::as_str), Some("focus"));
        assert_eq!(collect_from, vec!["focus".to_string()]);

        // Custom collectFrom automatically includes choice's own id
        let custom = UiAction::Callback {
            event: "run_daily_command".into(),
            data: HashMap::new(),
            collect_from: vec!["focus_1".into(), "quick_reminder".into()],
        };
        let resolved = resolve_choice_action("command_action", Some(&custom));
        let UiAction::Callback {
            event,
            collect_from,
            ..
        } = resolved
        else {
            panic!("expected callback");
        };
        assert_eq!(event, "run_daily_command");
        assert!(collect_from.contains(&"command_action".to_string()));
        assert!(collect_from.contains(&"focus_1".to_string()));

        // Choice with callback action lacking explicit event defaults to "choice_confirm"
        let choice_node = parse_gestu_ui(
            r#"{"type":"choice","id":"q1","action":{"type":"callback"},"options":["A","B"]}"#,
        )
        .expect("parses");
        assert!(matches!(
            choice_node,
            GestuUiNode::Choice {
                action: Some(UiAction::Callback { ref event, .. }),
                ..
            } if event == "choice_confirm"
        ));

        // Countdown timer deduplication prevents per-frame timer storm
        let key = "test-countdown-dedup-unique";
        finish_countdown_tick(key);
        assert!(try_schedule_countdown_tick(key));
        assert!(!try_schedule_countdown_tick(key));
        assert!(!try_schedule_countdown_tick(key));
        finish_countdown_tick(key);
        assert!(try_schedule_countdown_tick(key));
        finish_countdown_tick(key);
    }
}
