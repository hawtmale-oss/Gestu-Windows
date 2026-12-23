//! The short form of a live widget: a JSON description the app expands into the full widget.
//!
//! A full widget is a page of HTML and script, which a small local model writes slowly and often
//! gets wrong. Most widgets are the same shape — a few sliders, some numbers computed from them,
//! maybe a chart, maybe a "tell me more" button — so the model may instead write:
//!
//! ```json
//! {"title":"Compound growth",
//!  "inputs":[{"id":"rate","label":"Rate","min":0,"max":15,"step":0.5,"value":6,"suffix":"%"},
//!            {"id":"years","label":"Years","min":1,"max":40,"value":20}],
//!  "outputs":[{"label":"After {years} years","formula":"10000*(1+rate/100)^years","prefix":"$","format":"compact"}],
//!  "chart":{"type":"line","x_to":"years","series":[{"label":"Balance","y":"10000*(1+rate/100)^x"}]},
//!  "ask":[{"label":"Why does it curve?","prompt":"Explain why the curve bends upward"}]}
//! ```
//!
//! and the app builds the HTML on the same runtime as a hand-written widget. Formulas are
//! checked against an allowlist (numbers, the input ids, `x`, arithmetic, comparison, `?:` and a
//! few Math functions) before they become script, so the description cannot carry arbitrary code.

use std::collections::HashSet;

use serde::{Deserialize, Deserializer};

const MAX_INPUTS: usize = 8;
const MAX_OUTPUTS: usize = 6;
const MAX_SERIES: usize = 4;
const MAX_ASK: usize = 4;
const MAX_POINTS: usize = 400;
const MAX_FORMULA_CHARS: usize = 400;

/// Math functions a formula may call (written bare: `sqrt(x)`).
const MATH_FUNCS: &[&str] = &[
    "sqrt", "pow", "min", "max", "abs", "round", "floor", "ceil", "log", "log10", "log2", "exp",
    "sin", "cos", "tan", "asin", "acos", "atan", "sign", "hypot",
];
const MATH_CONSTS: &[&str] = &["PI", "E"];

fn parse_lenient_f64(v: &serde_json::Value) -> Option<f64> {
    match v {
        serde_json::Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Ok(x) = trimmed.parse::<f64>()
                && x.is_finite()
            {
                return Some(x);
            }
            let cleaned = trimmed
                .trim_start_matches(['$', '€', '£', '¥'])
                .trim_end_matches('%')
                .trim()
                .replace(',', "");
            cleaned.parse::<f64>().ok().filter(|x| x.is_finite())
        }
        _ => None,
    }
}

fn de_opt_f64<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(val.as_ref().and_then(parse_lenient_f64))
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawAsk {
    Text(String),
    Obj {
        #[serde(default, alias = "text", alias = "title", alias = "question")]
        label: Option<String>,
        #[serde(default, alias = "message", alias = "query")]
        prompt: Option<String>,
    },
}

fn de_asks<'de, D>(deserializer: D) -> Result<Vec<Ask>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        Many(Vec<RawAsk>),
        One(RawAsk),
    }

    let raw = match Option::<OneOrMany>::deserialize(deserializer)? {
        None => return Ok(Vec::new()),
        Some(OneOrMany::Many(v)) => v,
        Some(OneOrMany::One(x)) => vec![x],
    };
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        match item {
            RawAsk::Text(s) => {
                let t = s.trim().to_string();
                if !t.is_empty() {
                    out.push(Ask {
                        label: t,
                        prompt: None,
                    });
                }
            }
            RawAsk::Obj { label, prompt } => {
                let l = label
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let p = prompt
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                match (l, p) {
                    (Some(label), prompt) => out.push(Ask { label, prompt }),
                    (None, Some(prompt)) => out.push(Ask {
                        label: prompt.clone(),
                        prompt: Some(prompt),
                    }),
                    (None, None) => {}
                }
            }
        }
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
struct Spec {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    intro: Option<String>,
    #[serde(default)]
    inputs: Vec<Input>,
    #[serde(default)]
    outputs: Vec<Output>,
    #[serde(default)]
    chart: Option<Chart>,
    #[serde(default, deserialize_with = "de_asks")]
    ask: Vec<Ask>,
}

#[derive(Debug, Deserialize)]
struct Input {
    #[serde(alias = "name", alias = "key")]
    id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default, deserialize_with = "de_opt_f64")]
    min: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64")]
    max: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64")]
    step: Option<f64>,
    #[serde(default, alias = "default", deserialize_with = "de_opt_f64")]
    value: Option<f64>,
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    suffix: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Output {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(alias = "expr", alias = "expression")]
    formula: String,
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    suffix: Option<String>,
    /// "compact", a number of decimals, "percent", "currency", or "int".
    #[serde(default)]
    format: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct Chart {
    #[serde(default, rename = "type", alias = "chartType", alias = "chart_type")]
    kind: Option<String>,
    #[serde(default)]
    title: Option<String>,
    /// First x value (default 0).
    #[serde(default, alias = "xFrom")]
    x_from: Option<serde_json::Value>,
    /// Last x value: a number or an input id (default 10).
    #[serde(default, alias = "xTo")]
    x_to: Option<serde_json::Value>,
    #[serde(default, alias = "xStep", deserialize_with = "de_opt_f64")]
    x_step: Option<f64>,
    #[serde(default)]
    series: Vec<Series>,
    /// Shorthand for a single series.
    #[serde(default, alias = "formula", alias = "expr")]
    y: Option<String>,
    #[serde(default)]
    label: Option<String>,
    /// Static (or per-bar formula) labels and values alongside formula curves.
    #[serde(default)]
    labels: Vec<serde_json::Value>,
    #[serde(default, alias = "data")]
    values: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct Series {
    #[serde(default)]
    label: Option<String>,
    #[serde(default, alias = "formula", alias = "expr")]
    y: Option<String>,
    #[serde(default, alias = "data")]
    values: Vec<serde_json::Value>,
}

#[derive(Debug)]
struct Ask {
    label: String,
    prompt: Option<String>,
}

/// True when a widget fence holds the JSON short form rather than HTML.
pub fn is_spec(source: &str) -> bool {
    let unwrapped = crate::live_widget::strip_wrapping_fence(source);
    let t = skip_leading_json_comments(unwrapped);
    t.starts_with('{') && !t.contains("<script")
}

fn skip_leading_json_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("//") {
            s = rest.split_once('\n').map(|(_, b)| b).unwrap_or("");
        } else if let Some(rest) = s.strip_prefix("/*") {
            s = rest.split_once("*/").map(|(_, b)| b).unwrap_or("");
        } else {
            return s;
        }
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && id.len() <= 32
        && !MATH_FUNCS.contains(&id)
        && !MATH_CONSTS.contains(&id)
        && !matches!(id, "x" | "s" | "__proto__" | "constructor" | "prototype")
}

/// Normalizes a hyphenated (or space-separated) id like `"interest-rate"` into `"interest_rate"`
/// when the raw id consists solely of identifier characters, hyphens, or spaces.
fn sanitize_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if valid_id(trimmed) {
        return Some(trimmed.to_string());
    }
    if trimmed.is_empty()
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ' '))
    {
        return None;
    }
    let candidate: String = trimmed
        .chars()
        .map(|c| if c == '-' || c == ' ' { '_' } else { c })
        .collect();
    valid_id(&candidate).then_some(candidate)
}

fn is_ident_or_hyphen(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// Rewrites declared hyphenated/spaced identifier references (e.g. `interest-rate` -> `interest_rate`)
/// only on identifier boundaries so unrelated arithmetic is untouched.
fn rewrite_id_refs(text: &str, rewrites: &[(String, String)]) -> String {
    if rewrites.is_empty() || text.is_empty() {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    while i < len {
        let mut matched = false;
        for (old, new) in rewrites {
            let ob = old.as_bytes();
            let olen = ob.len();
            if olen > 0 && i + olen <= len && &bytes[i..i + olen] == ob {
                let prev_ok = i == 0 || !is_ident_or_hyphen(bytes[i - 1]);
                let next_ok = i + olen == len || !is_ident_or_hyphen(bytes[i + olen]);
                if prev_ok && next_ok {
                    out.push_str(new);
                    i += olen;
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            let ch = text[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Turns a spec formula into a JavaScript expression over `s.<id>` and `x`, or explains why it
/// is not allowed.
pub fn compile_formula(
    formula: &str,
    ids: &HashSet<String>,
    allow_x: bool,
) -> Result<String, String> {
    compile_formula_with(formula, ids, allow_x, &HashSet::new())
}

/// The identifier tokens of a formula, each with the text that follows it.
fn tokens_with_rest(formula: &str) -> Vec<(&str, &str)> {
    let b = formula.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_alphabetic() || b[i] == b'_' {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            // Skip the exponent of a number such as 1.5e3 — it is not a name.
            let in_number = st > 0 && (b[st - 1].is_ascii_digit() || b[st - 1] == b'.');
            if !in_number {
                out.push((&formula[st..i], &formula[i..]));
            }
            continue;
        }
        i += 1;
    }
    out
}

/// True when the text right after a name turns a whole percent into a fraction:
/// `/100`, `/ 1200` (monthly), `/(100*12)` or `*0.01`.
fn converts_percent(rest: &str) -> bool {
    let r = rest.trim_start();
    if let Some(after) = r.strip_prefix('/') {
        let a = after.trim_start().trim_start_matches('(').trim_start();
        return a.starts_with("100") || a.starts_with("1200");
    }
    if let Some(after) = r.strip_prefix('*') {
        return after.trim_start().starts_with("0.01");
    }
    false
}

/// Percent sliders the model forgot to divide by 100. A small model often writes
/// `(1+r/12)^(12*y)` for a "Rate %" slider set to 4, compounding at 400% and charting billions.
/// A slider counts when it shows a percent (`%` or "percent" in its label or suffix, range above
/// 1), feeds a growth formula (`^`, `pow`, `exp`), and no formula anywhere divides it by 100 —
/// any explicit conversion means the model has the scale right and nothing is changed.
fn unconverted_percent_ids(inputs: &[&Input], formulas: &[&str]) -> HashSet<String> {
    let mut fix = HashSet::new();
    for inp in inputs {
        let shown = format!(
            "{} {}",
            inp.label.as_deref().unwrap_or(""),
            inp.suffix.as_deref().unwrap_or("")
        )
        .to_ascii_lowercase();
        let is_percent = shown.contains('%') || shown.contains("percent");
        if !is_percent || inp.max.unwrap_or(100.0) <= 1.0 {
            continue;
        }
        let mut in_growth = false;
        let mut converted = false;
        for f in formulas {
            let uses: Vec<&str> = tokens_with_rest(f)
                .into_iter()
                .filter(|(w, _)| *w == inp.id)
                .map(|(_, rest)| rest)
                .collect();
            if uses.is_empty() {
                continue;
            }
            if uses.iter().any(|rest| converts_percent(rest)) {
                converted = true;
            }
            if f.contains('^') || f.contains("**") || f.contains("pow") || f.contains("exp") {
                in_growth = true;
            }
        }
        if in_growth && !converted {
            fix.insert(inp.id.clone());
        }
    }
    fix
}

/// [`compile_formula`], reading the ids in `percent_ids` as fractions (`rate` → `(s.rate/100)`).
fn compile_formula_with(
    formula: &str,
    ids: &HashSet<String>,
    allow_x: bool,
    percent_ids: &HashSet<String>,
) -> Result<String, String> {
    if formula.len() > MAX_FORMULA_CHARS {
        return Err("formula is too long".into());
    }
    let chars: Vec<char> = formula.chars().collect();
    let mut out = String::with_capacity(formula.len() + 16);
    let mut depth = 0i32;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_alphabetic() || c == '_' {
            let st = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[st..i].iter().collect();
            // Accept optional `Math.<fn>` / `Math.<const>` that models often emit from JS habits.
            if word == "Math" && chars.get(i) == Some(&'.') {
                i += 1;
                let mst = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let member: String = chars[mst..i].iter().collect();
                if member == "ln" {
                    out.push_str("Math.log");
                    continue;
                } else if member == "pi" {
                    out.push_str("Math.PI");
                    continue;
                } else if member == "e" {
                    out.push_str("Math.E");
                    continue;
                } else if MATH_FUNCS.contains(&member.as_str())
                    || MATH_CONSTS.contains(&member.as_str())
                {
                    out.push_str("Math.");
                    out.push_str(&member);
                    continue;
                }
                return Err(format!("unknown Math member `Math.{member}` in formula"));
            }
            // Accept optional `s.<id>` prefix when models write JS-style state references.
            if word == "s" && chars.get(i) == Some(&'.') {
                i += 1;
                let mst = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let member: String = chars[mst..i].iter().collect();
                if percent_ids.contains(&member) {
                    out.push_str("(s.");
                    out.push_str(&member);
                    out.push_str("/100)");
                    continue;
                } else if ids.contains(&member) {
                    out.push_str("s.");
                    out.push_str(&member);
                    continue;
                }
                return Err(format!("unknown name `s.{member}` in formula"));
            }
            if percent_ids.contains(&word) {
                out.push_str("(s.");
                out.push_str(&word);
                out.push_str("/100)");
            } else if ids.contains(&word) {
                out.push_str("s.");
                out.push_str(&word);
            } else if word == "x" && allow_x {
                out.push('x');
            } else if word == "ln" {
                out.push_str("Math.log");
            } else if word == "pi" {
                out.push_str("Math.PI");
            } else if word == "e" {
                out.push_str("Math.E");
            } else if MATH_FUNCS.contains(&word.as_str()) || MATH_CONSTS.contains(&word.as_str()) {
                out.push_str("Math.");
                out.push_str(&word);
            } else {
                return Err(format!("unknown name `{word}` in formula"));
            }
            continue;
        }
        if c.is_ascii_digit() || c == '.' {
            let st = i;
            while i < chars.len()
                && (chars[i].is_ascii_digit()
                    || chars[i] == '.'
                    || ((chars[i] == 'e' || chars[i] == 'E')
                        && i + 1 < chars.len()
                        && (chars[i + 1].is_ascii_digit()
                            || chars[i + 1] == '-'
                            || chars[i + 1] == '+')))
            {
                if (chars[i] == 'e' || chars[i] == 'E') && i + 1 < chars.len() {
                    out.push(chars[i]);
                    out.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                out.push(chars[i]);
                i += 1;
            }
            if chars[st..i].iter().filter(|c| **c == '.').count() > 1 {
                return Err("malformed number in formula".into());
            }
            continue;
        }
        match c {
            ' ' | '\t' | '\n' | '\r' | '\u{00A0}' => out.push(' '),
            '^' => out.push_str("**"),
            '−' | '–' => out.push('-'),
            '×' | '·' | '⋅' => out.push('*'),
            '÷' => out.push('/'),
            '≤' => out.push_str("<="),
            '≥' => out.push_str(">="),
            '≠' => out.push_str("!=="),
            'π' => out.push_str("Math.PI"),
            '+' | '-' | '*' | '/' | '%' | ',' | '?' | ':' => out.push(c),
            '(' => {
                depth += 1;
                out.push(c);
            }
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return Err("unbalanced parentheses in formula".into());
                }
                out.push(c);
            }
            '<' | '>' | '=' | '!' | '&' | '|' => {
                // Comparisons and logic for ?: — but never assignment.
                let next = chars.get(i + 1).copied();
                match (c, next) {
                    ('=', Some('=')) => {
                        out.push_str("===");
                        i += 2;
                        if chars.get(i) == Some(&'=') {
                            i += 1;
                        }
                        continue;
                    }
                    ('!', Some('=')) => {
                        out.push_str("!==");
                        i += 2;
                        if chars.get(i) == Some(&'=') {
                            i += 1;
                        }
                        continue;
                    }
                    ('<' | '>', Some('=')) => {
                        out.push(c);
                        out.push('=');
                        i += 2;
                        continue;
                    }
                    ('&', Some('&')) | ('|', Some('|')) => {
                        out.push(c);
                        out.push(c);
                        i += 2;
                        continue;
                    }
                    ('<' | '>', _) => out.push(c),
                    _ => return Err(format!("`{c}` is not allowed in a formula")),
                }
            }
            _ => return Err(format!("`{c}` is not allowed in a formula")),
        }
        i += 1;
    }
    if depth != 0 {
        return Err("unbalanced parentheses in formula".into());
    }
    if out.trim().is_empty() {
        return Err("empty formula".into());
    }
    Ok(out)
}

fn format_attrs(
    format: Option<&serde_json::Value>,
    prefix: Option<&str>,
    suffix: Option<&str>,
) -> String {
    let mut prefix = prefix.unwrap_or("").to_string();
    let mut suffix = suffix.unwrap_or("").to_string();
    let fmt = match format {
        Some(serde_json::Value::Number(n)) => n.as_u64().map(|d| d.min(6).to_string()),
        Some(serde_json::Value::String(s)) => match s.as_str() {
            "compact" => Some("compact".to_string()),
            "currency" | "dollar" | "usd" => {
                if prefix.is_empty() {
                    prefix = "$".into();
                }
                Some("2".to_string())
            }
            "percent" => {
                if suffix.is_empty() {
                    suffix = "%".into();
                }
                Some("1".to_string())
            }
            "int" | "integer" => Some("0".to_string()),
            other => other.parse::<u64>().ok().map(|d| d.min(6).to_string()),
        },
        _ => None,
    };
    let mut a = String::new();
    if let Some(f) = fmt {
        a.push_str(&format!(" data-format=\"{f}\""));
    }
    if !prefix.is_empty() {
        a.push_str(&format!(" data-prefix=\"{}\"", html_escape(&prefix)));
    }
    if !suffix.is_empty() {
        a.push_str(&format!(" data-suffix=\"{}\"", html_escape(&suffix)));
    }
    a
}

/// A label with `{id}` placeholders turned into live values.
fn label_html(label: &str, ids: &HashSet<String>) -> String {
    let mut out = String::new();
    let mut rest = label;
    while let Some(open) = rest.find('{') {
        out.push_str(&html_escape(&rest[..open]));
        match rest[open..].find('}') {
            Some(close) => {
                let name = rest[open + 1..open + close].trim();
                if ids.contains(name) {
                    out.push_str(&format!("<span data-text=\"{name}\"></span>"));
                } else {
                    out.push_str(&html_escape(&rest[open..open + close + 1]));
                }
                rest = &rest[open + close + 1..];
            }
            None => {
                out.push_str(&html_escape(&rest[open..]));
                rest = "";
            }
        }
    }
    out.push_str(&html_escape(rest));
    out
}

fn num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// Repairs common LLM JSON hiccups: wrapping fences, smart/curly quotes, `//` and `/* */`
/// comments outside strings, raw control chars inside strings, trailing commas, and missing or
/// extra trailing `}` / `]` delimiters.
fn repair_json(src: &str) -> String {
    let unwrapped = crate::live_widget::strip_wrapping_fence(src);
    let chars: Vec<char> = unwrapped.chars().collect();
    let len = chars.len();

    // Pass 1: normalize smart quotes outside strings, strip comments outside strings, and escape
    // raw newlines/tabs inside JSON strings.
    let mut cleaned = String::with_capacity(unwrapped.len());
    let mut in_str = false;
    let mut opened_curly = false;
    let mut escaped = false;
    let mut i = 0;
    while i < len {
        let c = chars[i];
        if in_str {
            if escaped {
                cleaned.push(c);
                escaped = false;
            } else if c == '\\' {
                cleaned.push(c);
                escaped = true;
            } else if c == '"' || (opened_curly && matches!(c, '\u{201D}' | '\u{201C}')) {
                cleaned.push('"');
                in_str = false;
                opened_curly = false;
            } else if c == '\n' {
                cleaned.push_str("\\n");
            } else if c == '\r' {
                cleaned.push_str("\\r");
            } else if c == '\t' {
                cleaned.push_str("\\t");
            } else {
                cleaned.push(c);
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            opened_curly = false;
            cleaned.push('"');
            i += 1;
            continue;
        }
        if matches!(c, '\u{201C}' | '\u{201D}' | '\u{201E}') {
            in_str = true;
            opened_curly = true;
            cleaned.push('"');
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < len {
            if chars[i + 1] == '/' {
                i += 2;
                while i < len && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            if chars[i + 1] == '*' {
                i += 2;
                while i + 1 < len && !(chars[i] == '*' && chars[i + 1] == '/') {
                    i += 1;
                }
                i = (i + 2).min(len);
                continue;
            }
        }
        cleaned.push(c);
        i += 1;
    }

    // Pass 2: strip trailing commas before `}` or `]` outside strings.
    let no_trailing = strip_trailing_commas(&cleaned);

    // Pass 3: balance missing or extra trailing `}` / `]` outside strings.
    let mut balanced = String::with_capacity(no_trailing.len() + 8);
    let mut stack: Vec<char> = Vec::new();
    let mut in_str = false;
    let mut escaped = false;
    for c in no_trailing.chars() {
        if in_str {
            balanced.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                balanced.push(c);
            }
            '{' => {
                stack.push('}');
                balanced.push(c);
            }
            '[' => {
                stack.push(']');
                balanced.push(c);
            }
            '}' | ']' => {
                if stack.last() == Some(&c) {
                    stack.pop();
                    balanced.push(c);
                } else if let Some(pos) = stack.iter().rposition(|&e| e == c) {
                    while stack.len() > pos + 1 {
                        if let Some(missing) = stack.pop() {
                            balanced.push(missing);
                        }
                    }
                    stack.pop();
                    balanced.push(c);
                }
                // Otherwise ignore stray extra closing bracket/brace.
            }
            _ => balanced.push(c),
        }
    }
    if in_str {
        balanced.push('"');
    }
    // Strip any trailing comma before appending missing closers.
    if !stack.is_empty() {
        let trimmed_end = balanced.trim_end();
        if let Some(stripped) = trimmed_end.strip_suffix(',') {
            balanced.truncate(stripped.len());
        }
        while let Some(missing) = stack.pop() {
            balanced.push(missing);
        }
    }
    strip_trailing_commas(&balanced)
}

/// Removes trailing commas before `}` or `]` outside JSON strings so minor local-model JSON
/// hiccups still parse cleanly.
fn strip_trailing_commas(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut in_str = false;
    let mut escaped = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if matches!(chars.get(j), Some('}' | ']')) {
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

fn json_label_string(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

/// Expands a JSON widget description into widget HTML for the normal widget pipeline.
pub fn expand(source: &str) -> Result<String, String> {
    let trimmed = source.trim();
    let mut spec: Spec = serde_json::from_str(trimmed)
        .or_else(|_| serde_json::from_str(&repair_json(trimmed)))
        .map_err(|e| format!("the widget description is not valid JSON ({e})"))?;
    if spec.inputs.is_empty() && spec.outputs.is_empty() && spec.chart.is_none() {
        return Err("the widget description has no inputs, outputs or chart".into());
    }

    // Sanitize hyphenated/spaced input & output IDs and collect identifier rewrites.
    let mut rewrites: Vec<(String, String)> = Vec::new();
    let mut ids = HashSet::new();
    for inp in spec.inputs.iter_mut().take(MAX_INPUTS) {
        let raw = inp.id.trim().to_string();
        let Some(clean) = sanitize_id(&raw) else {
            return Err(format!("`{}` is not a usable input id", inp.id));
        };
        if clean != raw {
            rewrites.push((raw, clean.clone()));
        }
        inp.id = clean.clone();
        ids.insert(clean);
    }
    for out in spec.outputs.iter_mut().take(MAX_OUTPUTS) {
        if let Some(raw_oid) = out.id.as_deref() {
            let raw = raw_oid.trim().to_string();
            if let Some(clean) = sanitize_id(&raw) {
                if clean != raw {
                    rewrites.push((raw, clean.clone()));
                }
                out.id = Some(clean);
            }
        }
    }
    // Longest raw ID first so e.g. `annual-interest-rate` rewrites before `interest-rate`.
    rewrites.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    rewrites.dedup_by(|a, b| a.0 == b.0);

    if !rewrites.is_empty() {
        for out in spec.outputs.iter_mut().take(MAX_OUTPUTS) {
            out.formula = rewrite_id_refs(&out.formula, &rewrites);
            if let Some(l) = &mut out.label {
                *l = rewrite_id_refs(l, &rewrites);
            }
        }
        if let Some(ch) = &mut spec.chart {
            for se in &mut ch.series {
                if let Some(y) = &mut se.y {
                    *y = rewrite_id_refs(y, &rewrites);
                }
                for val in &mut se.values {
                    if let serde_json::Value::String(s) = val {
                        *s = rewrite_id_refs(s, &rewrites);
                    }
                }
            }
            if let Some(y) = &mut ch.y {
                *y = rewrite_id_refs(y, &rewrites);
            }
            if let Some(serde_json::Value::String(s)) = &mut ch.x_from {
                *s = rewrite_id_refs(s, &rewrites);
            }
            if let Some(serde_json::Value::String(s)) = &mut ch.x_to {
                *s = rewrite_id_refs(s, &rewrites);
            }
            for val in &mut ch.values {
                if let serde_json::Value::String(s) = val {
                    *s = rewrite_id_refs(s, &rewrites);
                }
            }
        }
    }

    let inputs: Vec<&Input> = spec.inputs.iter().take(MAX_INPUTS).collect();
    let mut all_formulas: Vec<&str> = spec.outputs.iter().map(|o| o.formula.as_str()).collect();
    if let Some(ch) = &spec.chart {
        all_formulas.extend(ch.series.iter().filter_map(|se| se.y.as_deref()));
        all_formulas.extend(ch.y.as_deref());
    }
    let pct = unconverted_percent_ids(&inputs, &all_formulas);

    let mut html = String::new();
    let title = spec.title.clone().unwrap_or_else(|| "Live widget".into());
    html.push_str(&format!("<title>{}</title>\n", html_escape(&title)));
    if let Some(intro) = &spec.intro {
        html.push_str(&format!("<p class=\"muted\">{}</p>\n", html_escape(intro)));
    }

    // Results first, as the phone's widgets show them.
    let outputs: Vec<&Output> = spec.outputs.iter().take(MAX_OUTPUTS).collect();
    let mut output_js = Vec::new();
    let mut output_keys = Vec::with_capacity(outputs.len());
    if !outputs.is_empty() {
        html.push_str("<div class=\"grid\">");
        for (i, o) in outputs.iter().enumerate() {
            let expr = compile_formula_with(&o.formula, &ids, false, &pct)
                .map_err(|e| format!("output {}: {e}", i + 1))?;
            let key = match o.id.as_deref() {
                Some(oid) if valid_id(oid) && !ids.contains(oid) => {
                    ids.insert(oid.to_string());
                    oid.to_string()
                }
                _ => format!("__o{i}"),
            };
            // A formula that cannot produce a number at some slider position (0% interest in a
            // compound formula divides by zero) shows 0 rather than "NaN".
            output_js.push(format!("s.{key} = __num({expr});"));
            let label = o
                .label
                .as_deref()
                .map(|l| label_html(l, &ids))
                .unwrap_or_default();
            html.push_str(&format!(
                "<div class=\"stat\"><span class=\"v gold\" data-text=\"{key}\"{}></span><span class=\"l\">{label}</span></div>",
                format_attrs(o.format.as_ref(), o.prefix.as_deref(), o.suffix.as_deref())
            ));
            output_keys.push(key);
        }
        html.push_str("</div>\n");
    }

    for inp in &inputs {
        let min = inp.min.unwrap_or(0.0);
        let max = inp.max.unwrap_or(100.0).max(min + f64::EPSILON);
        let step = inp
            .step
            .unwrap_or(if max - min <= 2.0 { 0.01 } else { 1.0 });
        let label = inp.label.clone().unwrap_or_else(|| inp.id.clone());
        html.push_str(&format!(
            "<label>{} <span data-text=\"{}\"{}></span></label><input type=\"range\" data-bind=\"{}\" min=\"{}\" max=\"{}\" step=\"{}\">\n",
            html_escape(&label),
            inp.id,
            format_attrs(None, inp.prefix.as_deref(), inp.suffix.as_deref()),
            inp.id,
            num(min),
            num(max),
            num(step)
        ));
    }

    // Chart: formula curves (x from x_from to x_to) OR static/formula `labels` + `values` arrays.
    let mut chart_js = String::new();
    let mut chart_needs_plot = false;
    if let Some(ch) = &spec.chart {
        let kind = match ch.kind.as_deref() {
            Some("bar") => "bar",
            Some("pie") => "pie",
            Some("doughnut") => "doughnut",
            Some("area") => "area",
            _ => "line",
        };
        let mut formula_series: Vec<(String, String)> = Vec::new();
        for (i, se) in ch.series.iter().take(MAX_SERIES).enumerate() {
            if let Some(y) = &se.y {
                let expr = compile_formula_with(y, &ids, true, &pct)
                    .map_err(|e| format!("chart series {}: {e}", i + 1))?;
                formula_series.push((se.label.clone().unwrap_or_default(), expr));
            }
        }
        if formula_series.is_empty()
            && let Some(y) = &ch.y
        {
            let expr =
                compile_formula_with(y, &ids, true, &pct).map_err(|e| format!("chart: {e}"))?;
            formula_series.push((ch.label.clone().unwrap_or_default(), expr));
        }

        if !formula_series.is_empty() {
            let bound = |v: Option<&serde_json::Value>, default: f64| -> Result<String, String> {
                match v {
                    None => Ok(num(default)),
                    Some(serde_json::Value::Number(n)) => Ok(num(n.as_f64().unwrap_or(default))),
                    Some(serde_json::Value::String(s)) if ids.contains(s.as_str()) => {
                        Ok(format!("s.{s}"))
                    }
                    Some(serde_json::Value::String(s)) => {
                        if let Some(n) = parse_lenient_f64(&serde_json::Value::String(s.clone())) {
                            Ok(num(n))
                        } else {
                            compile_formula_with(s, &ids, false, &pct)
                        }
                    }
                    Some(other) => Err(format!("chart range `{other}` is not a number or input")),
                }
            };
            let from = bound(ch.x_from.as_ref(), 0.0)?;
            let to = bound(ch.x_to.as_ref(), 10.0)?;
            let step = ch
                .x_step
                .filter(|v| *v > 0.0)
                .map(num)
                .unwrap_or_else(|| "0".into());
            if let Some(t) = &ch.title {
                html.push_str(&format!("<div class=\"muted\">{}</div>\n", html_escape(t)));
            }
            html.push_str("<canvas id=\"gestu-chart\"></canvas>\n");
            let datasets: Vec<String> = formula_series
                .iter()
                .map(|(label, _)| {
                    format!(
                        "{{label: {}, data: [], fill: {}}}",
                        serde_json::to_string(label).unwrap_or_default(),
                        formula_series.len() == 1
                    )
                })
                .collect();
            let fns: Vec<String> = formula_series
                .iter()
                .map(|(_, expr)| format!("function(s, x){{ return Number({expr}); }}"))
                .collect();
            chart_js = format!(
                "const __chart = new Chart(document.getElementById('gestu-chart'), {{type: '{kind}', data: {{labels: [], datasets: [{}]}}}});\nconst __ys = [{}];\nfunction __plot(s){{\n  const a = Number({from}), b = Number({to});\n  let st = {step};\n  if (!(st > 0)) st = Math.max((b - a) / 60, Math.abs(b - a) <= 60 ? 1 : 0.001);\n  const xs = [];\n  for (let x = a; x <= b + 1e-9 && xs.length < {MAX_POINTS}; x += st) xs.push(Math.round(x * 1e6) / 1e6);\n  __chart.data.labels = xs;\n  __ys.forEach(function(f, i){{ __chart.data.datasets[i].data = xs.map(function(x){{ const v = f(s, x); return isFinite(v) ? v : null; }}); }});\n  __chart.update();\n}}\n",
                datasets.join(", "),
                fns.join(", ")
            );
            chart_needs_plot = true;
        } else {
            // Static or per-item formula `labels` + `values` arrays.
            let mut raw_datasets: Vec<(String, &[serde_json::Value])> = ch
                .series
                .iter()
                .take(MAX_SERIES)
                .filter(|se| !se.values.is_empty())
                .map(|se| (se.label.clone().unwrap_or_default(), se.values.as_slice()))
                .collect();
            if raw_datasets.is_empty() && !ch.values.is_empty() {
                raw_datasets.push((ch.label.clone().unwrap_or_default(), ch.values.as_slice()));
            }
            if !raw_datasets.is_empty() {
                let max_len = raw_datasets
                    .iter()
                    .map(|(_, vals)| vals.len())
                    .max()
                    .unwrap_or(0)
                    .min(MAX_POINTS);
                let labels: Vec<String> = if !ch.labels.is_empty() {
                    ch.labels
                        .iter()
                        .take(MAX_POINTS)
                        .map(json_label_string)
                        .collect()
                } else {
                    (1..=max_len).map(|idx| idx.to_string()).collect()
                };
                let mut any_dynamic = false;
                let mut static_ds = Vec::with_capacity(raw_datasets.len());
                let mut dynamic_ds = Vec::with_capacity(raw_datasets.len());
                for (di, (label, vals)) in raw_datasets.iter().enumerate() {
                    let mut js_items = Vec::with_capacity(vals.len().min(MAX_POINTS));
                    for v in vals.iter().take(MAX_POINTS) {
                        if v.is_null() {
                            js_items.push("null".to_string());
                        } else if let Some(n) = parse_lenient_f64(v) {
                            js_items.push(num(n));
                        } else if let Some(s) = v.as_str() {
                            let expr = compile_formula_with(s, &ids, false, &pct)
                                .map_err(|e| format!("chart values {}: {e}", di + 1))?;
                            any_dynamic = true;
                            js_items.push(format!("__num({expr})"));
                        } else {
                            js_items.push("null".to_string());
                        }
                    }
                    let label_json = serde_json::to_string(label).unwrap_or_default();
                    let fill = kind == "line" && raw_datasets.len() == 1;
                    if any_dynamic {
                        static_ds.push(format!("{{label: {label_json}, data: [], fill: {fill}}}"));
                    } else {
                        static_ds.push(format!(
                            "{{label: {label_json}, data: [{}], fill: {fill}}}",
                            js_items.join(", ")
                        ));
                    }
                    dynamic_ds.push(format!("function(s){{ return [{}]; }}", js_items.join(", ")));
                }
                if let Some(t) = &ch.title {
                    html.push_str(&format!("<div class=\"muted\">{}</div>\n", html_escape(t)));
                }
                html.push_str("<canvas id=\"gestu-chart\"></canvas>\n");
                let labels_json = serde_json::to_string(&labels).unwrap_or_else(|_| "[]".into());
                if any_dynamic {
                    chart_js = format!(
                        "const __chart = new Chart(document.getElementById('gestu-chart'), {{type: '{kind}', data: {{labels: {labels_json}, datasets: [{}]}}}});\nconst __dsFns = [{}];\nfunction __plot(s){{\n  __dsFns.forEach(function(f, i){{ __chart.data.datasets[i].data = f(s); }});\n  __chart.update();\n}}\n",
                        static_ds.join(", "),
                        dynamic_ds.join(", ")
                    );
                    chart_needs_plot = true;
                } else {
                    chart_js = format!(
                        "const __chart = new Chart(document.getElementById('gestu-chart'), {{type: '{kind}', data: {{labels: {labels_json}, datasets: [{}]}}}});\n",
                        static_ds.join(", ")
                    );
                }
            }
        }
    }

    let asks: Vec<&Ask> = spec.ask.iter().take(MAX_ASK).collect();
    if !asks.is_empty() {
        html.push_str("<div class=\"row\">");
        for a in asks {
            let prompt = a.prompt.clone().unwrap_or_else(|| a.label.clone());
            html.push_str(&format!(
                "<button onclick=\"Gestu.send({})\">{}</button>",
                html_escape(&serde_json::to_string(&prompt).unwrap_or_default()),
                html_escape(&a.label)
            ));
        }
        html.push_str("</div>\n");
    }

    // The store: every input at its starting value, every output computed on each change.
    let initial: Vec<String> = inputs
        .iter()
        .map(|i| {
            let min = i.min.unwrap_or(0.0);
            let max = i.max.unwrap_or(100.0);
            let v = i
                .value
                .unwrap_or((min + max) / 2.0)
                .clamp(min.min(max), max.max(min));
            format!("{}: {}", i.id, num(v))
        })
        .chain(output_keys.iter().map(|k| format!("{k}: 0")))
        .collect();
    html.push_str("<script>\n");
    html.push_str("function __num(v){ v = Number(v); return isFinite(v) ? v : 0; }\n");
    html.push_str(&chart_js);
    html.push_str(&format!(
        "Gestu.state({{{}}}, function(s){{\n  {}\n  {}\n}});\n",
        initial.join(", "),
        output_js.join("\n  "),
        if chart_needs_plot { "__plot(s);" } else { "" }
    ));
    html.push_str("</script>\n");
    Ok(html)
}

/// A one-screen widget explaining why a description could not be built, so the failure is
/// visible rather than an empty card.
pub fn error_widget(reason: &str) -> String {
    format!(
        "<title>Widget could not be built</title><p class=\"muted\">{}</p>",
        html_escape(reason)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPOUND: &str = r#"{"title":"Compound growth",
      "inputs":[{"id":"rate","label":"Rate","min":0,"max":15,"step":0.5,"value":6,"suffix":"%"},
                {"id":"years","label":"Years","min":1,"max":40,"value":20}],
      "outputs":[{"label":"After {years} years","formula":"10000*(1+rate/100)^years","prefix":"$","format":"compact"}],
      "chart":{"type":"line","x_to":"years","series":[{"label":"Balance","y":"10000*(1+rate/100)^x"}]},
      "ask":[{"label":"Why does it curve?","prompt":"Explain why the curve bends upward"}]}"#;

    #[test]
    fn expands_the_compound_example() {
        assert!(is_spec(COMPOUND));
        let html = expand(COMPOUND).expect("expands");
        assert!(html.contains("<title>Compound growth</title>"));
        assert!(html.contains("data-bind=\"rate\" min=\"0\" max=\"15\" step=\"0.5\""));
        assert!(html.contains("s.__o0 = __num(10000*(1+s.rate/100)**s.years);"));
        assert!(html.contains("After <span data-text=\"years\"></span> years"));
        assert!(html.contains("data-format=\"compact\" data-prefix=\"$\""));
        assert!(html.contains("new Chart("));
        assert!(html.contains("Gestu.send(&quot;Explain why the curve bends upward&quot;)"));
        assert!(html.contains("Gestu.state({rate: 6, years: 20, __o0: 0}"));
    }

    #[test]
    fn formulas_reject_code() {
        let ids: HashSet<String> = ["a".to_string()].into_iter().collect();
        assert!(compile_formula("a*2 + sqrt(a)", &ids, false).is_ok());
        assert!(compile_formula("fetch(1)", &ids, false).is_err());
        assert!(compile_formula("a = 3", &ids, false).is_err());
        assert!(compile_formula("constructor", &ids, false).is_err());
        assert!(compile_formula("a; alert(1)", &ids, false).is_err());
        assert!(compile_formula("'x'", &ids, false).is_err());
        assert!(
            compile_formula("x * 2", &ids, false).is_err(),
            "x only inside charts"
        );
        assert_eq!(
            compile_formula("a >= 2 ? 1 : 0", &ids, false).unwrap(),
            "s.a >= 2 ? 1 : 0"
        );
        assert_eq!(
            compile_formula("1.5e3 * PI", &ids, false).unwrap(),
            "1.5e3 * Math.PI"
        );
    }

    #[test]
    fn the_example_models_are_taught_expands() {
        let guide = gestu_llm::prompt_ui::LOCAL_WIDGET_SPEC_GUIDE;
        let start = guide.find("```gestu-widget\n").expect("fence") + "```gestu-widget\n".len();
        let end = guide[start..].find("\n```").expect("close") + start;
        let html = expand(&guide[start..end]).expect("the taught example must build");
        assert!(html.contains("data-bind=\"rate\""));
        assert!(html.contains("new Chart("));
    }

    #[test]
    fn percent_sliders_the_model_forgot_to_divide_are_read_as_percents() {
        // Bonsai's real reply: `r/12` on a "Interest rate %" slider at 4 charted $6 billion.
        let bonsai = r#"{"title":"Savings Calculator","inputs":[{"id":"p","label":"Monthly deposit $","min":50,"max":1000,"step":50,"value":200},{"id":"r","label":"Interest rate %","min":0,"max":10,"step":0.5,"value":4},{"id":"y","label":"Years","min":1,"max":40,"step":1,"value":10}],"outputs":[{"label":"Future balance","formula":"p*((1+r/12)^(12*y)-1)/(r/12)","prefix":"$","format":"compact"}],"chart":{"x_to":"y","series":[{"label":"Balance","y":"p*((1+r/12)^(12*x)-1)/(r/12)"}]}}"#;
        let html = expand(bonsai).unwrap();
        assert!(
            html.contains("s.p*((1+(s.r/100)/12)**(12*s.y)-1)/((s.r/100)/12)"),
            "{html}"
        );

        // Already converted anywhere → left exactly as written.
        let html = expand(COMPOUND).unwrap();
        assert!(html.contains("10000*(1+s.rate/100)**s.years"));
        let monthly = r#"{"inputs":[{"id":"r","label":"Rate %","max":10,"value":4},{"id":"n","label":"Months","max":60,"value":12}],"outputs":[{"formula":"(1+r/1200)^n"}]}"#;
        assert!(expand(monthly).unwrap().contains("(1+s.r/1200)**s.n"));

        // A percent that is only shown, not compounded, is left alone.
        let shown = r#"{"inputs":[{"id":"t","label":"Tip %","max":30,"value":15},{"id":"b","label":"Bill","max":500,"value":80}],"outputs":[{"formula":"b*t/100"},{"formula":"t","format":"percent"}]}"#;
        let html = expand(shown).unwrap();
        assert!(html.contains("__num(s.t)"));
        // A 0–1 fraction slider is not a whole percent.
        let frac = r#"{"inputs":[{"id":"g","label":"Growth %","min":0,"max":0.2,"value":0.05}],"outputs":[{"formula":"100*(1+g)^10"}]}"#;
        assert!(expand(frac).unwrap().contains("100*(1+s.g)**10"));
    }

    #[test]
    fn html_wins_over_json_detection() {
        assert!(!is_spec(
            "<title>T</title><script>const a = {b:1};</script>"
        ));
        assert!(!is_spec("{\"title\":\"x\"}<script>evil()</script>"));
    }

    #[test]
    fn bad_descriptions_explain_themselves() {
        assert!(expand("{not json").unwrap_err().contains("not valid JSON"));
        assert!(
            expand("{\"title\":\"empty\"}")
                .unwrap_err()
                .contains("no inputs")
        );
        let bad = r#"{"inputs":[{"id":"a"}],"outputs":[{"formula":"window.open()"}]}"#;
        assert!(expand(bad).unwrap_err().contains("unknown name"));
    }

    #[test]
    fn tolerates_math_prefix_chained_outputs_aliases_and_trailing_commas() {
        let spec = r#"{
            "title": "Loan",
            "inputs": [
                {"id": "loan", "label": "Loan", "min": 1000, "max": 50000, "default": 10000,},
                {"id": "years", "label": "Years", "min": 1, "max": 10, "value": 5,}
            ],
            "outputs": [
                {"id": "yearly", "label": "Per year", "expr": "loan / years", "format": "currency",},
                {"label": "Compound check", "formula": "Math.round(yearly * Math.pow(1.05, years))", "format": "int",}
            ],
            "chart": {"x_to": "years", "series": [{"label": "Paid", "formula": "yearly * x",},],},
        }"#;
        let html = expand(spec).expect("expands resiliently");
        assert!(html.contains("s.yearly = __num(s.loan / s.years);"));
        assert!(html.contains("Math.round(s.yearly * Math.pow(1.05, s.years))"));
        assert!(html.contains("s.yearly * x"));
        assert!(html.contains("loan: 10000, years: 5, yearly: 0, __o1: 0"));
        assert!(compile_formula("Math.constructor()", &HashSet::new(), false).is_err());
    }

    #[test]
    fn supports_quoted_numbers_hyphenated_ids_camelcase_chart_and_ask_variants() {
        let spec = r#"{
            "title": "Mortgage",
            "inputs": [
                {"name": "interest-rate", "label": "Rate", "min": "0", "max": "15", "step": "0.5", "value": "6", "suffix": "%"},
                {"key": "term-years", "label": "Years", "min": "1", "max": "30", "value": "15"}
            ],
            "outputs": [
                {"label": "At {interest-rate}% for {term-years}y", "formula": "100000 * (1 + interest-rate / 100)^term-years", "format": "currency"}
            ],
            "chart": {
                "type": "line",
                "xFrom": "0",
                "xTo": "term-years",
                "xStep": "1",
                "series": [{"label": "Balance", "y": "100000 * (1 + interest-rate / 100)^x"}]
            },
            "ask": [
                "Why does rate matter?",
                {"text": "Compare 15 vs 30 years"},
                {"label": "Fees", "prompt": "Explain closing costs"}
            ]
        }"#;
        let html = expand(spec).expect("expands hyphenated & quoted spec");
        assert!(html.contains(r#"data-bind="interest_rate" min="0" max="15" step="0.5""#), "{html}");
        assert!(html.contains(r#"data-bind="term_years" min="1" max="30" step="1""#), "{html}");
        assert!(html.contains("s.__o0 = __num(100000 * (1 + s.interest_rate / 100)**s.term_years);"), "{html}");
        assert!(html.contains("At <span data-text=\"interest_rate\"></span>% for <span data-text=\"term_years\"></span>y"), "{html}");
        assert!(html.contains("const a = Number(0), b = Number(s.term_years);"), "{html}");
        assert!(html.contains("let st = 1;"), "{html}");
        assert!(html.contains("Gestu.send(&quot;Why does rate matter?&quot;)"), "{html}");
        assert!(html.contains("Gestu.send(&quot;Compare 15 vs 30 years&quot;)"), "{html}");
        assert!(html.contains("Gestu.send(&quot;Explain closing costs&quot;)"), "{html}");
    }

    #[test]
    fn supports_static_chart_labels_and_values() {
        let spec = r#"{
            "title": "Quarterly Sales",
            "chart": {
                "type": "bar",
                "labels": ["Q1", "Q2", "Q3", "Q4"],
                "values": [120, "180", 240, 310]
            }
        }"#;
        let html = expand(spec).expect("expands static bar chart");
        assert!(html.contains("<canvas id=\"gestu-chart\"></canvas>"), "{html}");
        assert!(html.contains("type: 'bar'"), "{html}");
        assert!(html.contains(r#"labels: ["Q1","Q2","Q3","Q4"]"#), "{html}");
        assert!(html.contains("data: [120, 180, 240, 310]"), "{html}");
    }

    #[test]
    fn formulas_support_ln_pi_e_unicode_ops_newlines_and_state_prefix() {
        let ids: HashSet<String> = ["rate".to_string(), "t".to_string()].into_iter().collect();
        assert_eq!(
            compile_formula("ln(e^t) + pi * 2", &ids, false).unwrap(),
            "Math.log(Math.E**s.t) + Math.PI * 2"
        );
        assert_eq!(
            compile_formula("s.rate × 10 ÷ 2 − 1\n+ s.t\r", &ids, false).unwrap(),
            "s.rate * 10 / 2 - 1 + s.t "
        );
        // Security: s.<unknown> and s.constructor must still be rejected!
        assert!(compile_formula("s.constructor", &ids, false).is_err());
        assert!(compile_formula("s.unknown", &ids, false).is_err());
        // If an input is named `e`, it shadows the Euler constant cleanly.
        let ids_with_e: HashSet<String> = ["e".to_string()].into_iter().collect();
        assert_eq!(compile_formula("e * 2", &ids_with_e, false).unwrap(), "s.e * 2");
    }

    #[test]
    fn repairs_comments_curly_quotes_fences_and_unbalanced_brackets() {
        let fenced_and_commented = "```json\r\n// widget comment\r\n{\r\n  /* block comment */\r\n  \u{201C}title\u{201D}: \u{201C}Repaired\u{201D},\r\n  \"inputs\": [{\"id\": \"x_val\", \"min\": 0, \"max\": 10, \"value\": 5,}],\r\n  \"outputs\": [{\"label\": \"Double\", \"formula\": \"x_val * 2\",}]\r\n}}}\r\n```";
        assert!(is_spec(fenced_and_commented));
        let html = expand(fenced_and_commented).expect("repairs comments, curly quotes, fence, extra braces");
        assert!(html.contains("<title>Repaired</title>"), "{html}");
        assert!(html.contains("s.__o0 = __num(s.x_val * 2);"), "{html}");

        // Missing closing `]` before outer `}` and truncated EOF closing delimiters.
        let missing_bracket = r#"{"title":"Trunc","inputs":[{"id":"n","max":10,"value":3}}"#;
        let html_bracket = expand(missing_bracket).expect("balances missing closing bracket");
        assert!(html_bracket.contains("data-bind=\"n\""), "{html_bracket}");

        let missing_outer = r#"{"title":"Trunc","inputs":[{"id":"n","max":10,"value":3}]"#;
        let html2 = expand(missing_outer).expect("balances missing closing brace");
        assert!(html2.contains("data-bind=\"n\""), "{html2}");
    }

    #[test]
    fn rewrite_id_refs_handles_multibyte_utf8_without_panicking() {
        let rewrites = vec![("a-b".to_string(), "a_b".to_string())];
        assert_eq!(rewrite_id_refs("ab×2 − a-b ÷ π", &rewrites), "ab×2 − a_b ÷ π");
        assert_eq!(rewrite_id_refs("€a-b—{a-b}", &rewrites), "€a_b—{a_b}");

        let spec = r#"{
            "title": "Unicode — Hyphen",
            "inputs": [
                {"id": "a-b", "label": "€ Value", "min": "1", "max": "10", "value": "5"}
            ],
            "outputs": [
                {"label": "Result — €{a-b}", "formula": "a-b × π − 1 ÷ 2"}
            ]
        }"#;
        let html = expand(spec).expect("expands hyphenated ID with multibyte Unicode operators/labels");
        assert!(html.contains("s.__o0 = __num(s.a_b * Math.PI - 1 / 2);"), "{html}");
        assert!(html.contains("Result — €<span data-text=\"a_b\"></span>"), "{html}");
    }
}
