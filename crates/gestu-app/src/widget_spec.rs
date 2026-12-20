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

use serde::Deserialize;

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
    #[serde(default)]
    ask: Vec<Ask>,
}

#[derive(Debug, Deserialize)]
struct Input {
    id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    min: Option<f64>,
    #[serde(default)]
    max: Option<f64>,
    #[serde(default)]
    step: Option<f64>,
    #[serde(default, alias = "default")]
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
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    title: Option<String>,
    /// First x value (default 0).
    #[serde(default)]
    x_from: Option<serde_json::Value>,
    /// Last x value: a number or an input id (default 10).
    #[serde(default)]
    x_to: Option<serde_json::Value>,
    #[serde(default)]
    x_step: Option<f64>,
    #[serde(default)]
    series: Vec<Series>,
    /// Shorthand for a single series.
    #[serde(default, alias = "formula", alias = "expr")]
    y: Option<String>,
    #[serde(default)]
    label: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Series {
    #[serde(default)]
    label: Option<String>,
    #[serde(alias = "formula", alias = "expr")]
    y: String,
}

#[derive(Debug, Deserialize)]
struct Ask {
    label: String,
    #[serde(default)]
    prompt: Option<String>,
}

/// True when a widget fence holds the JSON short form rather than HTML.
pub fn is_spec(source: &str) -> bool {
    let t = source.trim_start();
    t.starts_with('{') && !t.contains("<script")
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
        && id != "x"
        && id != "s"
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
                if MATH_FUNCS.contains(&member.as_str()) || MATH_CONSTS.contains(&member.as_str()) {
                    out.push_str("Math.");
                    out.push_str(&member);
                    continue;
                }
                return Err(format!("unknown Math member `Math.{member}` in formula"));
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
            ' ' | '\t' => out.push(' '),
            '^' => out.push_str("**"),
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

/// Expands a JSON widget description into widget HTML for the normal widget pipeline.
pub fn expand(source: &str) -> Result<String, String> {
    let trimmed = source.trim();
    let spec: Spec = serde_json::from_str(trimmed)
        .or_else(|_| serde_json::from_str(&strip_trailing_commas(trimmed)))
        .map_err(|e| format!("the widget description is not valid JSON ({e})"))?;
    if spec.inputs.is_empty() && spec.outputs.is_empty() && spec.chart.is_none() {
        return Err("the widget description has no inputs, outputs or chart".into());
    }

    let inputs: Vec<&Input> = spec.inputs.iter().take(MAX_INPUTS).collect();
    let mut ids = HashSet::new();
    for inp in &inputs {
        if !valid_id(&inp.id) {
            return Err(format!("`{}` is not a usable input id", inp.id));
        }
        ids.insert(inp.id.clone());
    }
    let mut all_formulas: Vec<&str> = spec.outputs.iter().map(|o| o.formula.as_str()).collect();
    if let Some(ch) = &spec.chart {
        all_formulas.extend(ch.series.iter().map(|se| se.y.as_str()));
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

    // Chart: x runs from x_from to x_to (a number or an input id), each series is y(x).
    let mut chart_js = String::new();
    if let Some(ch) = &spec.chart {
        let mut series: Vec<(String, String)> = Vec::new();
        for (i, se) in ch.series.iter().take(MAX_SERIES).enumerate() {
            let expr = compile_formula_with(&se.y, &ids, true, &pct)
                .map_err(|e| format!("chart series {}: {e}", i + 1))?;
            series.push((se.label.clone().unwrap_or_default(), expr));
        }
        if series.is_empty()
            && let Some(y) = &ch.y
        {
            let expr =
                compile_formula_with(y, &ids, true, &pct).map_err(|e| format!("chart: {e}"))?;
            series.push((ch.label.clone().unwrap_or_default(), expr));
        }
        if !series.is_empty() {
            let bound = |v: Option<&serde_json::Value>, default: f64| -> Result<String, String> {
                match v {
                    None => Ok(num(default)),
                    Some(serde_json::Value::Number(n)) => Ok(num(n.as_f64().unwrap_or(default))),
                    Some(serde_json::Value::String(s)) if ids.contains(s.as_str()) => {
                        Ok(format!("s.{s}"))
                    }
                    Some(serde_json::Value::String(s)) => compile_formula(s, &ids, false),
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
            let kind = match ch.kind.as_deref() {
                Some("bar") => "bar",
                _ => "line",
            };
            if let Some(t) = &ch.title {
                html.push_str(&format!("<div class=\"muted\">{}</div>\n", html_escape(t)));
            }
            html.push_str("<canvas id=\"gestu-chart\"></canvas>\n");
            let datasets: Vec<String> = series
                .iter()
                .map(|(label, _)| {
                    format!(
                        "{{label: {}, data: [], fill: {}}}",
                        serde_json::to_string(label).unwrap_or_default(),
                        series.len() == 1
                    )
                })
                .collect();
            let fns: Vec<String> = series
                .iter()
                .map(|(_, expr)| format!("function(s, x){{ return Number({expr}); }}"))
                .collect();
            chart_js = format!(
                "const __chart = new Chart(document.getElementById('gestu-chart'), {{type: '{kind}', data: {{labels: [], datasets: [{}]}}}});\nconst __ys = [{}];\nfunction __plot(s){{\n  const a = Number({from}), b = Number({to});\n  let st = {step};\n  if (!(st > 0)) st = Math.max((b - a) / 60, Math.abs(b - a) <= 60 ? 1 : 0.001);\n  const xs = [];\n  for (let x = a; x <= b + 1e-9 && xs.length < {MAX_POINTS}; x += st) xs.push(Math.round(x * 1e6) / 1e6);\n  __chart.data.labels = xs;\n  __ys.forEach(function(f, i){{ __chart.data.datasets[i].data = xs.map(function(x){{ const v = f(s, x); return isFinite(v) ? v : null; }}); }});\n  __chart.update();\n}}\n",
                datasets.join(", "),
                fns.join(", ")
            );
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
        if chart_js.is_empty() {
            ""
        } else {
            "__plot(s);"
        }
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
}
