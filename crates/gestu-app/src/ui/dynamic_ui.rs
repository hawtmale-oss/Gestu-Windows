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

#[derive(Debug, Clone, PartialEq)]
pub enum GestuUiNode {
    Column {
        id: Option<String>,
        children: Vec<GestuUiNode>,
    },
    Row {
        id: Option<String>,
        children: Vec<GestuUiNode>,
    },
    Card {
        id: Option<String>,
        title: Option<String>,
        children: Vec<GestuUiNode>,
        action: Option<UiAction>,
    },
    Grid {
        id: Option<String>,
        columns: usize,
        children: Vec<GestuUiNode>,
    },
    Divider {
        id: Option<String>,
    },
    Heading {
        id: Option<String>,
        text: String,
        level: u8,
    },
    Text {
        id: Option<String>,
        value: String,
        style: TextStyleKind,
        bold: bool,
        italic: bool,
        color: Option<String>,
    },
    Badge {
        id: Option<String>,
        value: String,
        color: Option<String>,
    },
    Progress {
        id: Option<String>,
        value: Option<f32>,
        label: Option<String>,
    },
    Stat {
        id: Option<String>,
        value: String,
        label: String,
        description: Option<String>,
    },
    KeyValue {
        id: Option<String>,
        key: String,
        value: String,
    },
    Alert {
        id: Option<String>,
        title: Option<String>,
        message: String,
        severity: AlertSeverityKind,
    },
    Quote {
        id: Option<String>,
        text: String,
        source: Option<String>,
    },
    Code {
        id: Option<String>,
        code: String,
        language: Option<String>,
    },
    List {
        id: Option<String>,
        items: Vec<GestuUiNode>,
        ordered: bool,
    },
    Table {
        id: Option<String>,
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Chart {
        id: Option<String>,
        title: Option<String>,
        labels: Vec<String>,
        values: Vec<f32>,
        color: Option<String>,
    },
    Button {
        id: Option<String>,
        label: String,
        variant: ButtonVariantKind,
        enabled: bool,
        action: Option<UiAction>,
    },
    TextInput {
        id: String,
        label: Option<String>,
        placeholder: Option<String>,
        value: Option<String>,
    },
    Checkbox {
        id: String,
        label: String,
        checked: bool,
    },
    Switch {
        id: String,
        label: String,
        checked: bool,
    },
    Select {
        id: String,
        label: Option<String>,
        options: Vec<String>,
        selected: Option<String>,
    },
    ChipGroup {
        id: String,
        chips: Vec<ChipSpec>,
        multi: bool,
        selectable: bool,
    },
    Choice {
        id: String,
        label: Option<String>,
        options: Vec<ChoiceOptionSpec>,
        selected: Vec<String>,
        confirm_label: Option<String>,
        action: Option<UiAction>,
    },
    Slider {
        id: String,
        label: Option<String>,
        value: f32,
        min: f32,
        max: f32,
        step: f32,
    },
    Tabs {
        id: Option<String>,
        tabs: Vec<TabSpec>,
        selected_index: usize,
    },
    Accordion {
        id: Option<String>,
        title: String,
        children: Vec<GestuUiNode>,
        expanded: bool,
    },
    /// A drawn illustration (`svg`); generated-image prompts and URLs show their caption only.
    Image {
        id: Option<String>,
        svg: Option<String>,
        alt: Option<String>,
        height: Option<f32>,
    },
    /// A named glyph (mapped to an emoji) or an emoji itself.
    Icon {
        id: Option<String>,
        name: String,
        size: f32,
        color: Option<String>,
    },
    /// A circle with the person's initials.
    Avatar {
        id: Option<String>,
        name: String,
        size: f32,
    },
    /// A timer counting down from when the card first appeared; fires its action at zero.
    Countdown {
        id: Option<String>,
        seconds: u64,
        label: Option<String>,
        action: Option<UiAction>,
    },
}

/// Parse a `gestu-ui` fenced JSON body into a `GestuUiNode` tree.
/// Supports both a single JSON object and NDJSON (one object per line).
/// Returns `None` if JSON is incomplete or describes no recognized UI component
/// (allowing callers to fall back to a formatted code block during streaming).
pub fn parse_gestu_ui(raw: &str) -> Option<GestuUiNode> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // NDJSON support: multiple lines each starting with '{'
    let lines: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() > 1 && lines.iter().all(|l| l.starts_with('{')) {
        let mut children = Vec::new();
        for line in lines {
            if let Ok(val) = serde_json::from_str::<Value>(line)
                && let Some(node) = parse_node(&val)
            {
                children.push(node);
            }
        }
        if !children.is_empty() {
            return Some(GestuUiNode::Column { id: None, children });
        }
    }

    let repaired = fix_common_key_syntax(trimmed);
    let val: Value = serde_json::from_str(&repaired).ok()?;
    parse_node(&val)
}

fn fix_common_key_syntax(raw: &str) -> String {
    // Fix occasional LLM typo `"children=[` -> `"children":[`
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"'
            && i + 2 < bytes.len()
            && bytes[i + 1] == b'='
            && (bytes[i + 2] == b'[' || bytes[i + 2] == b'{')
        {
            out.push('"');
            out.push(':');
            i += 2;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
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

fn parse_children(obj: &serde_json::Map<String, Value>, key: &str) -> Vec<GestuUiNode> {
    obj.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    if let Some(s) = v.as_str() {
                        Some(GestuUiNode::Text {
                            id: None,
                            value: s.to_string(),
                            style: TextStyleKind::Body,
                            bold: false,
                            italic: false,
                            color: None,
                        })
                    } else {
                        parse_node(v)
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_action(v: Option<&Value>) -> Option<UiAction> {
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
                .unwrap_or("submit")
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

fn parse_node(val: &Value) -> Option<GestuUiNode> {
    let obj = val.as_object()?;
    let node_type = str_field(obj, &["type"])?.trim().to_ascii_lowercase();
    let id = str_field(obj, &["id"]).map(str::to_string);

    match node_type.as_str() {
        "column" | "box" | "vstack" => Some(GestuUiNode::Column {
            id,
            children: parse_children(obj, "children"),
        }),
        "row" | "hstack" => Some(GestuUiNode::Row {
            id,
            children: parse_children(obj, "children"),
        }),
        "card" => Some(GestuUiNode::Card {
            id,
            title: str_field(obj, &["title"]).map(str::to_string),
            children: parse_children(obj, "children"),
            action: parse_action(obj.get("action")),
        }),
        "grid" => Some(GestuUiNode::Grid {
            id,
            columns: obj
                .get("columns")
                .and_then(Value::as_u64)
                .unwrap_or(2)
                .clamp(1, 4) as usize,
            children: parse_children(obj, "children"),
        }),
        "divider" | "separator" | "hr" => Some(GestuUiNode::Divider { id }),
        "heading" | "header" => Some(GestuUiNode::Heading {
            id,
            text: string_field_coerced(obj, &["text", "value", "title", "label"])
                .unwrap_or_default(),
            level: obj
                .get("level")
                .and_then(Value::as_u64)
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
            let bold = obj.get("bold").and_then(Value::as_bool).unwrap_or(false)
                || (raw_val.starts_with("**") && raw_val.ends_with("**") && raw_val.len() > 4);
            let value = raw_val.replace("**", "");
            Some(GestuUiNode::Text {
                id,
                value,
                style,
                bold,
                italic: obj.get("italic").and_then(Value::as_bool).unwrap_or(false),
                color: str_field(obj, &["color"]).map(str::to_string),
            })
        }
        "badge" | "tag" | "pill" => Some(GestuUiNode::Badge {
            id,
            value: string_field_coerced(obj, &["value", "label", "text"]).unwrap_or_default(),
            color: str_field(obj, &["color", "variant"]).map(str::to_string),
        }),
        "progress" => {
            let raw = obj.get("value").and_then(Value::as_f64).map(|v| v as f32);
            let normalized = raw.map(|v| {
                if v > 1.0 {
                    (v / 100.0).clamp(0.0, 1.0)
                } else {
                    v.clamp(0.0, 1.0)
                }
            });
            Some(GestuUiNode::Progress {
                id,
                value: normalized,
                label: str_field(obj, &["label", "title"]).map(str::to_string),
            })
        }
        "stat" | "metric" => Some(GestuUiNode::Stat {
            id,
            value: string_field_coerced(obj, &["value", "metric"]).unwrap_or_default(),
            label: string_field_coerced(obj, &["label", "title"]).unwrap_or_default(),
            description: str_field(obj, &["description", "subtitle", "delta"]).map(str::to_string),
        }),
        "key_value" | "kv" => Some(GestuUiNode::KeyValue {
            id,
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
                title: str_field(obj, &["title"]).map(str::to_string),
                message: string_field_coerced(obj, &["message", "text", "value"])
                    .unwrap_or_default(),
                severity,
            })
        }
        "quote" | "blockquote" => Some(GestuUiNode::Quote {
            id,
            text: string_field_coerced(obj, &["text", "value"]).unwrap_or_default(),
            source: str_field(obj, &["source", "author"]).map(str::to_string),
        }),
        "code" => Some(GestuUiNode::Code {
            id,
            code: string_field_coerced(obj, &["code", "value", "text"]).unwrap_or_default(),
            language: str_field(obj, &["language", "lang"]).map(str::to_string),
        }),
        "list" => Some(GestuUiNode::List {
            id,
            items: parse_children(obj, "items"),
            ordered: obj.get("ordered").and_then(Value::as_bool).unwrap_or(false),
        }),
        "table" => {
            let headers = obj
                .get("headers")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(string_coerced).collect())
                .unwrap_or_default();
            let rows = obj
                .get("rows")
                .and_then(Value::as_array)
                .map(|r| {
                    r.iter()
                        .filter_map(Value::as_array)
                        .map(|row| row.iter().map(string_coerced).collect())
                        .collect()
                })
                .unwrap_or_default();
            Some(GestuUiNode::Table { id, headers, rows })
        }
        "chart" => {
            let labels = obj
                .get("labels")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(string_coerced).collect())
                .unwrap_or_default();
            let values = obj
                .get("values")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0) as f32).collect())
                .unwrap_or_default();
            Some(GestuUiNode::Chart {
                id,
                title: str_field(obj, &["title"]).map(str::to_string),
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
                label: string_field_coerced(obj, &["label", "text", "title", "value"])
                    .unwrap_or_else(|| "Action".into()),
                variant,
                enabled: obj.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                action: parse_action(obj.get("action")),
            })
        }
        "text_input" | "input" | "text_field" => Some(GestuUiNode::TextInput {
            id: id.unwrap_or_else(|| "input".into()),
            label: str_field(obj, &["label"]).map(str::to_string),
            placeholder: str_field(obj, &["placeholder"]).map(str::to_string),
            value: string_field_coerced(obj, &["value"]),
        }),
        "checkbox" => Some(GestuUiNode::Checkbox {
            id: id.unwrap_or_else(|| "checkbox".into()),
            label: string_field_coerced(obj, &["label", "text"]).unwrap_or_default(),
            checked: obj.get("checked").and_then(Value::as_bool).unwrap_or(false),
        }),
        "switch" | "toggle" => Some(GestuUiNode::Switch {
            id: id.unwrap_or_else(|| "switch".into()),
            label: string_field_coerced(obj, &["label", "text"]).unwrap_or_default(),
            checked: obj.get("checked").and_then(Value::as_bool).unwrap_or(false),
        }),
        "select" | "radio_group" | "dropdown" => {
            let options = obj
                .get("options")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(string_coerced).collect())
                .unwrap_or_default();
            Some(GestuUiNode::Select {
                id: id.unwrap_or_else(|| "select".into()),
                label: str_field(obj, &["label"]).map(str::to_string),
                options,
                selected: str_field(obj, &["selected", "value"]).map(str::to_string),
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
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(GestuUiNode::ChipGroup {
                id: id.unwrap_or_else(|| "chips".into()),
                chips,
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
            let selected = obj
                .get("selected")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(string_coerced).collect())
                .unwrap_or_default();
            Some(GestuUiNode::Choice {
                id: id.unwrap_or_else(|| "choice".into()),
                label: str_field(obj, &["label"]).map(str::to_string),
                options,
                selected,
                confirm_label: str_field(obj, &["confirmLabel", "confirm_label"])
                    .map(str::to_string),
                action: parse_action(obj.get("action")),
            })
        }
        "slider" => {
            let min = obj.get("min").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let max = obj.get("max").and_then(Value::as_f64).unwrap_or(100.0) as f32;
            let val = obj
                .get("value")
                .and_then(Value::as_f64)
                .map(|v| v as f32)
                .unwrap_or(min)
                .clamp(min, max.max(min));
            let step = obj
                .get("step")
                .and_then(Value::as_f64)
                .map(|v| v as f32)
                .filter(|&s| s > 0.0)
                .unwrap_or_else(|| ((max - min) / 10.0).max(1.0));
            Some(GestuUiNode::Slider {
                id: id.unwrap_or_else(|| "slider".into()),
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
                                children: parse_children(to, "children"),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let selected_index = obj
                .get("selectedIndex")
                .or_else(|| obj.get("selected_index"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            Some(GestuUiNode::Tabs {
                id,
                tabs,
                selected_index,
            })
        }
        "accordion" => Some(GestuUiNode::Accordion {
            id,
            title: string_field_coerced(obj, &["title", "label"]).unwrap_or_default(),
            children: parse_children(obj, "children"),
            expanded: obj
                .get("expanded")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }),
        "image" | "illustration" => Some(GestuUiNode::Image {
            id,
            svg: str_field(obj, &["svg"])
                .filter(|s| s.to_ascii_lowercase().contains("<svg"))
                .map(str::to_string),
            alt: string_field_coerced(obj, &["alt", "caption", "title"]),
            height: obj.get("height").and_then(Value::as_f64).map(|h| h as f32),
        }),
        "icon" => Some(GestuUiNode::Icon {
            id,
            name: string_field_coerced(obj, &["name", "icon", "value"]).unwrap_or_default(),
            size: obj
                .get("size")
                .and_then(Value::as_f64)
                .unwrap_or(24.0)
                .clamp(12.0, 72.0) as f32,
            color: str_field(obj, &["color"]).map(str::to_string),
        }),
        "avatar" => Some(GestuUiNode::Avatar {
            id,
            name: string_field_coerced(obj, &["name", "label", "value"]).unwrap_or_default(),
            size: obj
                .get("size")
                .and_then(Value::as_f64)
                .unwrap_or(40.0)
                .clamp(24.0, 80.0) as f32,
        }),
        "countdown" | "timer" => Some(GestuUiNode::Countdown {
            id,
            seconds: obj
                .get("seconds")
                .and_then(Value::as_f64)
                .unwrap_or(60.0)
                .clamp(0.0, 86_400.0) as u64,
            label: string_field_coerced(obj, &["label", "title"]),
            action: parse_action(obj.get("action")),
        }),
        _ => None,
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

/// The glyph for an `icon` node: an emoji name passes through; a Material-style name maps to the
/// closest emoji, so every name in the catalogue draws something meaningful.
fn icon_glyph(name: &str) -> String {
    let n = name.trim();
    if n.chars().any(|c| !c.is_ascii()) {
        return n.to_string();
    }
    let g = match n.to_ascii_lowercase().as_str() {
        "home" => "🏠",
        "settings" => "⚙️",
        "search" => "🔍",
        "add" => "➕",
        "delete" => "🗑️",
        "edit" => "✏️",
        "check" => "✔️",
        "check_circle" | "verified" => "✅",
        "close" => "✖️",
        "arrow_back" => "⬅️",
        "arrow_forward" => "➡️",
        "star" => "⭐",
        "favorite" => "❤️",
        "share" => "🔗",
        "info" => "ℹ️",
        "warning" => "⚠️",
        "person" | "account_circle" => "👤",
        "group" => "👥",
        "mail" => "✉️",
        "phone" => "📞",
        "calendar" => "📅",
        "location" | "pin" => "📍",
        "refresh" | "sync" => "🔄",
        "menu" => "☰",
        "more" => "⋯",
        "send" => "📤",
        "notifications" => "🔔",
        "trending_up" => "📈",
        "trending_down" => "📉",
        "trending_flat" => "➖",
        "thumb_up" => "👍",
        "thumb_down" => "👎",
        "visibility" => "👁️",
        "lock" | "shield" => "🔒",
        "shopping_cart" => "🛒",
        "play" => "▶️",
        "pause" => "⏸️",
        "stop" => "⏹️",
        "download" => "⬇️",
        "upload" => "⬆️",
        "cloud" => "☁️",
        "attachment" => "📎",
        "link" => "🔗",
        "code" | "terminal" => "💻",
        "build" => "🛠️",
        "bug" => "🐞",
        "lightbulb" => "💡",
        "science" => "🔬",
        "school" => "🎓",
        "work" => "💼",
        "language" | "earth" | "translate" => "🌐",
        "dark_mode" => "🌙",
        "light_mode" => "☀️",
        "bolt" => "⚡",
        "rocket" => "🚀",
        "money" => "💰",
        "credit_card" => "💳",
        "receipt" => "🧾",
        "inventory" => "📦",
        "category" => "🗂️",
        "dashboard" | "analytics" | "chart" | "show_chart" => "📊",
        "pie_chart" => "🥧",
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
        "speed" => "⏱️",
        "health" => "🩺",
        "fitness" => "🏋️",
        "food" => "🍽️",
        "coffee" => "☕",
        "airplane" => "✈️",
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
        "premium" => "💎",
        _ => "•",
    };
    g.to_string()
}

fn color_from_name(name: Option<&str>, palette: &GestuPalette) -> gpui_kit::Hsla {
    match name.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("primary") => argb_to_hsla(palette.primary),
        Some("secondary") => argb_to_hsla(palette.secondary),
        Some("tertiary") => argb_to_hsla(palette.tertiary),
        Some("error" | "danger") => argb_to_hsla(palette.error),
        Some("muted" | "variant") => argb_to_hsla(palette.on_surface_variant),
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

    let node_id = match node {
        GestuUiNode::Column { id, .. }
        | GestuUiNode::Row { id, .. }
        | GestuUiNode::Card { id, .. }
        | GestuUiNode::Grid { id, .. }
        | GestuUiNode::Divider { id }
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
    };

    if st.is_hidden(node_id) {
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
            let (bg, fg) = match color.as_deref().map(str::to_ascii_lowercase).as_deref() {
                Some("secondary") => (
                    argb_to_hsla(palette.secondary_container),
                    argb_to_hsla(palette.on_secondary_container),
                ),
                Some("error" | "danger") => (
                    argb_to_hsla(palette.error_container),
                    argb_to_hsla(palette.on_error_container),
                ),
                Some("success" | "ok") => (
                    argb_alpha(palette.tertiary, 0.22),
                    argb_to_hsla(palette.tertiary),
                ),
                _ => (
                    argb_to_hsla(palette.primary_container),
                    argb_to_hsla(palette.on_primary_container),
                ),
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
                    let init = value.clone().unwrap_or_default();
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
        GestuUiNode::Checkbox { id, label, checked } => {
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
        GestuUiNode::Switch { id, label, checked } => {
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
                let is_sel = current.as_deref() == Some(opt.as_str());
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
                    .child(opt.clone());
                if let Some(store) = st.store_clone() {
                    let ck = st.card_key.clone();
                    let fid = id.clone();
                    let val = opt.clone();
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
            chips,
            multi,
            selectable,
        } => {
            let cur_single = st.get_value(id);
            let cur_multi = st.get_multi(id).unwrap_or_default();
            let mut row = div().w_full().flex().flex_row().flex_wrap().gap(px(6.0));
            for chip in chips {
                let is_sel = if !selectable {
                    false
                } else if *multi {
                    cur_multi.iter().any(|v| v == &chip.value)
                } else {
                    cur_single.as_deref() == Some(chip.value.as_str())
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
                        el = el.on_click(move |_, _, cx| {
                            let mut guard = lock_recover(&store);
                            let c = guard.card_mut(&ck);
                            if is_multi {
                                let list = c.multi_values.entry(fid.clone()).or_default();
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
            row.into_any_element()
        }
        GestuUiNode::Choice {
            id,
            label,
            options,
            selected,
            confirm_label,
            action,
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
            let act = action.clone().unwrap_or_else(|| UiAction::Callback {
                event: if id.is_empty() {
                    "choice_confirmed".into()
                } else {
                    id.clone()
                },
                data: HashMap::new(),
                collect_from: vec![id.clone()],
            });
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
                        .insert(f1.clone(), format!("{next_down:.2}"));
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
                        .insert(f2.clone(), format!("{next_up:.2}"));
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
        } => {
            let key = format!(
                "{}:{}",
                st.card_key,
                id.clone().unwrap_or_else(|| "countdown".into())
            );
            let remaining = countdown_remaining(&key, *seconds);
            if let Some(ctx) = st.ui_ctx.as_deref_mut() {
                if remaining > 0 {
                    // Tick once a second while the timer runs.
                    ctx.cx
                        .spawn(async move |cx| {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(1000))
                                .await;
                            let _ = cx.update(|cx| cx.refresh_windows());
                        })
                        .detach();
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
}
