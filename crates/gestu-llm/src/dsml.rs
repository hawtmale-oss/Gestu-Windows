//! Fallback parsers & stream suppressor for text-encoded tool calls.
//!
//! Some cloud providers or local `llama-server` templates occasionally emit
//! tool calls inline in `content` instead of structured OpenAI `tool_calls`:
//!
//! 1. **DeepSeek DSML:** `<｜DSML｜ calls><｜DSML｜ invoke name="..."><｜DSML｜ parameter name="..." string="true">...</｜DSML｜ parameter></｜DSML｜ invoke></｜DSML｜ calls>`
//!    (supports fullwidth `｜` or ASCII `|`, `calls` / `function_calls` / `tool_calls`, optional whitespace)
//! 2. **Qwen / Hermes:** `<tool_call>{"name":"...","arguments":{...}}</tool_call>`
//! 3. **Mistral:** `[TOOL_CALLS] [{"name":"...","arguments":{...}}]`
//! 4. **Qwen3-Coder / Llama XML:** `<function=name><parameter=key>value</parameter></function>`
//!    (either standalone or wrapped inside `<tool_call>...</tool_call>`)

use gestu_storage::models::ToolCallRecord;
use serde_json::{Map, Value};

use crate::stream::ToolSchema;

const OPEN_FULLWIDTH: &str = "<\u{FF5C}DSML\u{FF5C}";
const OPEN_ASCII: &str = "<|DSML|";
const CLOSE_FULLWIDTH: &str = "</\u{FF5C}DSML\u{FF5C}";
const CLOSE_ASCII: &str = "</|DSML|";

const OPEN_TOOL_CALL: &str = "<tool_call>";
const CLOSE_TOOL_CALL: &str = "</tool_call>";
const OPEN_MISTRAL: &str = "[TOOL_CALLS]";
const OPEN_FUNCTION_EQ: &str = "<function=";
const CLOSE_FUNCTION: &str = "</function>";

/// Fast pre-check for DeepSeek DSML markers.
pub fn contains_dsml_marker(text: &str) -> bool {
    text.contains(OPEN_FULLWIDTH) || text.contains(OPEN_ASCII)
}

/// Fast pre-check for any supported text-encoded tool-call marker.
pub fn contains_text_tool_call_marker(text: &str) -> bool {
    contains_dsml_marker(text)
        || text.contains(OPEN_TOOL_CALL)
        || text.contains(OPEN_MISTRAL)
        || text.contains(OPEN_FUNCTION_EQ)
}

#[derive(Debug, Clone)]
struct ParsedTag<'a> {
    closing: bool,
    name: &'a str,
    attrs: &'a str,
    end: usize,
}

fn match_dsml_tag(input: &str, start: usize) -> Option<ParsedTag<'_>> {
    let rest = input.get(start..)?;
    let (closing, after_prefix) = if let Some(r) = rest.strip_prefix(OPEN_FULLWIDTH) {
        (false, r)
    } else if let Some(r) = rest.strip_prefix(OPEN_ASCII) {
        (false, r)
    } else if let Some(r) = rest.strip_prefix(CLOSE_FULLWIDTH) {
        (true, r)
    } else if let Some(r) = rest.strip_prefix(CLOSE_ASCII) {
        (true, r)
    } else {
        return None;
    };

    let close_bracket = find_tag_close(after_prefix)?;
    let inside = after_prefix[..close_bracket].trim();
    if inside.is_empty() {
        return None;
    }
    let name_end = inside
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(inside.len());
    let name = &inside[..name_end];
    let attrs = inside[name_end..].trim();
    let prefix_len = rest.len() - after_prefix.len();
    Some(ParsedTag {
        closing,
        name,
        attrs,
        end: start + prefix_len + close_bracket + 1,
    })
}

/// Finds the closing `>` of a DSML opening/closing tag, skipping quoted attribute values.
fn find_tag_close(s: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        }
    }
    None
}

fn parse_attr<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = attrs;
    while !rest.is_empty() {
        rest = rest.trim_start();
        let eq = rest.find('=')?;
        let attr_name = rest[..eq].trim();
        let after_eq = rest[eq + 1..].trim_start();
        let quote = after_eq.chars().next()?;
        if quote != '"' && quote != '\'' {
            let end = after_eq
                .find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(after_eq.len());
            let val = &after_eq[..end];
            if attr_name.eq_ignore_ascii_case(key) {
                return Some(val);
            }
            rest = &after_eq[end..];
            continue;
        }
        let body = &after_eq[quote.len_utf8()..];
        let close_q = body.find(quote)?;
        let val = &body[..close_q];
        if attr_name.eq_ignore_ascii_case(key) {
            return Some(val);
        }
        rest = &body[close_q + quote.len_utf8()..];
    }
    None
}

fn is_container_tag(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "calls" | "function_calls" | "tool_calls"
    )
}

fn find_next_dsml_pos(input: &str, from: usize) -> Option<usize> {
    let slice = input.get(from..)?;
    let a = slice.find(OPEN_FULLWIDTH);
    let b = slice.find(OPEN_ASCII);
    let c = slice.find(CLOSE_FULLWIDTH);
    let d = slice.find(CLOSE_ASCII);
    [a, b, c, d].into_iter().flatten().min().map(|off| from + off)
}

/// Finds the start & end byte offsets of the next matching closing DSML tag with `target_name`.
fn find_closing_tag(input: &str, from: usize, target_name: &str) -> Option<(usize, usize)> {
    let mut cursor = from;
    while let Some(pos) = find_next_dsml_pos(input, cursor) {
        if let Some(tag) = match_dsml_tag(input, pos)
            && tag.closing
            && tag.name.eq_ignore_ascii_case(target_name)
        {
            return Some((pos, tag.end));
        }
        cursor = pos + 1;
        while cursor < input.len() && !input.is_char_boundary(cursor) {
            cursor += 1;
        }
    }
    None
}

/// Parses one `<｜DSML｜ invoke name="...">...</｜DSML｜ invoke>` starting at `tag`.
fn parse_invoke(input: &str, open_tag: &ParsedTag<'_>) -> Option<(String, String, usize)> {
    let tool_name = parse_attr(open_tag.attrs, "name")?.trim();
    if tool_name.is_empty() {
        return None;
    }
    let (close_start, close_end) = find_closing_tag(input, open_tag.end, "invoke")?;
    let body = &input[open_tag.end..close_start];
    let mut args = Map::new();

    let mut pos = 0usize;
    while let Some(tag_pos) = find_next_dsml_pos(body, pos) {
        let Some(tag) = match_dsml_tag(body, tag_pos) else {
            pos = tag_pos + 1;
            while pos < body.len() && !body.is_char_boundary(pos) {
                pos += 1;
            }
            continue;
        };
        if !tag.closing && tag.name.eq_ignore_ascii_case("parameter") {
            let param_name = parse_attr(tag.attrs, "name").map(str::trim).unwrap_or("");
            let string_attr = parse_attr(tag.attrs, "string");
            if let Some((val_end, param_close_end)) = find_closing_tag(body, tag.end, "parameter") {
                if !param_name.is_empty() {
                    let raw_val = &body[tag.end..val_end];
                    let value = match string_attr.map(|s| s.trim().to_ascii_lowercase()).as_deref()
                    {
                        Some("false") => serde_json::from_str::<Value>(raw_val.trim())
                            .unwrap_or_else(|_| Value::String(raw_val.to_string())),
                        _ => Value::String(raw_val.to_string()),
                    };
                    args.insert(param_name.to_string(), value);
                }
                pos = param_close_end;
                continue;
            }
        }
        pos = tag.end;
    }

    let arguments = serde_json::to_string(&Value::Object(args)).unwrap_or_else(|_| "{}".into());
    Some((tool_name.to_string(), arguments, close_end))
}

/// Computes byte ranges of Markdown fenced code blocks (` ``` ` / `~~~`) so
/// example markup inside code fences is never treated as executable tool calls.
fn fenced_code_ranges(input: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut open: Option<(usize, char, usize)> = None;
    let mut offset = 0usize;
    for line in input.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let fence_char = trimmed.chars().next();
        if let Some(ch @ ('`' | '~')) = fence_char {
            let count = trimmed.chars().take_while(|&c| c == ch).count();
            if count >= 3 {
                match open {
                    None => {
                        open = Some((offset, ch, count));
                    }
                    Some((start, open_ch, open_count))
                        if open_ch == ch
                            && count >= open_count
                            && trimmed[count..].trim().is_empty() =>
                    {
                        ranges.push((start, offset + line.len()));
                        open = None;
                    }
                    _ => {}
                }
            }
        }
        offset += line.len();
    }
    if let Some((start, _, _)) = open {
        ranges.push((start, input.len()));
    }
    ranges
}

fn inside_ranges(pos: usize, ranges: &[(usize, usize)]) -> bool {
    ranges.iter().any(|&(s, e)| pos >= s && pos < e)
}

fn strip_spans_from_text(text: &str, spans: &[(usize, usize)]) -> String {
    let mut cleaned = String::with_capacity(text.len());
    let mut last = 0usize;
    for &(start, end) in spans {
        if start > last {
            cleaned.push_str(&text[last..start]);
        }
        last = end.max(last);
    }
    if last < text.len() {
        cleaned.push_str(&text[last..]);
    }
    cleaned.trim().to_string()
}

/// Recovers DeepSeek DSML tool calls from assistant `text`.
pub fn recover_dsml_tool_calls(
    text: &str,
    offered_schemas: &[ToolSchema],
) -> Option<(String, Vec<ToolCallRecord>)> {
    if offered_schemas.is_empty() || !contains_dsml_marker(text) {
        return None;
    }
    let fences = fenced_code_ranges(text);
    let mut calls: Vec<ToolCallRecord> = Vec::new();
    let mut strip_spans: Vec<(usize, usize)> = Vec::new();

    let mut cursor = 0usize;
    while let Some(pos) = find_next_dsml_pos(text, cursor) {
        if inside_ranges(pos, &fences) {
            cursor = pos + 1;
            while cursor < text.len() && !text.is_char_boundary(cursor) {
                cursor += 1;
            }
            continue;
        }
        let Some(tag) = match_dsml_tag(text, pos) else {
            cursor = pos + 1;
            while cursor < text.len() && !text.is_char_boundary(cursor) {
                cursor += 1;
            }
            continue;
        };

        if !tag.closing && is_container_tag(tag.name) {
            let container_name = tag.name;
            let (block_end, close_end) = find_closing_tag(text, tag.end, container_name)
                .unwrap_or((text.len(), text.len()));
            let mut block_calls = Vec::new();
            let mut inner = tag.end;
            while inner < block_end {
                let Some(inv_pos) = find_next_dsml_pos(text, inner) else {
                    break;
                };
                if inv_pos >= block_end {
                    break;
                }
                if let Some(inv_tag) = match_dsml_tag(text, inv_pos)
                    && !inv_tag.closing
                    && inv_tag.name.eq_ignore_ascii_case("invoke")
                    && let Some((name, arguments, inv_end)) = parse_invoke(text, &inv_tag)
                    && offered_schemas.iter().any(|s| s.name == name)
                {
                    let idx = calls.len() + block_calls.len();
                    block_calls.push(ToolCallRecord {
                        id: format!("call_dsml_{idx}_{name}"),
                        name,
                        arguments,
                        thought_signature: None,
                        responses_reasoning_items: None,
                    });
                    inner = inv_end;
                    continue;
                }
                inner = inv_pos + 1;
                while inner < text.len() && !text.is_char_boundary(inner) {
                    inner += 1;
                }
            }
            if !block_calls.is_empty() {
                calls.extend(block_calls);
                strip_spans.push((pos, close_end));
            }
            cursor = close_end;
        } else if !tag.closing && tag.name.eq_ignore_ascii_case("invoke") {
            if let Some((name, arguments, inv_end)) = parse_invoke(text, &tag)
                && offered_schemas.iter().any(|s| s.name == name)
            {
                let idx = calls.len();
                calls.push(ToolCallRecord {
                    id: format!("call_dsml_{idx}_{name}"),
                    name,
                    arguments,
                    thought_signature: None,
                    responses_reasoning_items: None,
                });
                strip_spans.push((pos, inv_end));
                cursor = inv_end;
                continue;
            }
            cursor = tag.end;
        } else {
            cursor = tag.end;
        }
    }

    if calls.is_empty() {
        return None;
    }

    Some((strip_spans_from_text(text, &strip_spans), calls))
}

/// Converts a single JSON object (`{"name": "...", "arguments": {...}}`) into a
/// validated `(name, arguments_json)` pair if `name` is in `offered_schemas`.
fn parse_json_tool_call_obj(
    val: &Value,
    offered_schemas: &[ToolSchema],
) -> Option<(String, String)> {
    let obj = val.as_object()?;
    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if !offered_schemas.iter().any(|s| s.name == name) {
        return None;
    }
    let args_str = match obj.get("arguments").or_else(|| obj.get("parameters")) {
        None | Some(Value::Null) => "{}".to_string(),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                "{}".to_string()
            } else {
                trimmed.to_string()
            }
        }
        Some(other) => serde_json::to_string(other).unwrap_or_else(|_| "{}".into()),
    };
    Some((name.to_string(), args_str))
}

/// Parses Qwen3-Coder / Llama XML `<function=name><parameter=k>v</parameter></function>`
/// starting at `start` (must point to `<function=`).
fn parse_function_eq_block(
    input: &str,
    start: usize,
    offered_schemas: &[ToolSchema],
) -> Option<(String, String, usize)> {
    let rest = input.get(start..)?.strip_prefix(OPEN_FUNCTION_EQ)?;
    let name_end = rest.find('>')?;
    let name = rest[..name_end]
        .trim()
        .trim_matches(|c| c == '"' || c == '\'');
    if name.is_empty() || !offered_schemas.iter().any(|s| s.name == name) {
        return None;
    }
    let body_start = start + OPEN_FUNCTION_EQ.len() + name_end + 1;
    let close_rel = input.get(body_start..)?.find(CLOSE_FUNCTION)?;
    let body = &input[body_start..body_start + close_rel];
    let close_end = body_start + close_rel + CLOSE_FUNCTION.len();

    let schema = offered_schemas.iter().find(|s| s.name == name);
    let prop_types = schema
        .and_then(|s| s.parameters.get("properties"))
        .and_then(|p| p.as_object());

    let mut args = Map::new();
    let mut pos = 0usize;
    while let Some(rel) = body.get(pos..)?.find("<parameter=") {
        let p_start = pos + rel + "<parameter=".len();
        let Some(gt) = body.get(p_start..)?.find('>') else {
            break;
        };
        let p_name = body[p_start..p_start + gt]
            .trim()
            .trim_matches(|c| c == '"' || c == '\'');
        let val_start = p_start + gt + 1;
        let Some(p_close_rel) = body.get(val_start..)?.find("</parameter>") else {
            break;
        };
        let raw_val = &body[val_start..val_start + p_close_rel];
        // Strip single surrounding newline that Qwen3-Coder often emits around param values
        let trimmed_nl = raw_val
            .strip_prefix('\n')
            .unwrap_or(raw_val)
            .strip_suffix('\n')
            .unwrap_or_else(|| raw_val.strip_prefix('\n').unwrap_or(raw_val));
        if !p_name.is_empty() {
            let expected_type = prop_types
                .and_then(|props| props.get(p_name))
                .and_then(|p| p.get("type"))
                .and_then(|t| t.as_str());
            let val = match expected_type {
                Some("boolean" | "integer" | "number" | "array" | "object") => {
                    serde_json::from_str::<Value>(trimmed_nl.trim())
                        .unwrap_or_else(|_| Value::String(trimmed_nl.to_string()))
                }
                _ => Value::String(trimmed_nl.to_string()),
            };
            args.insert(p_name.to_string(), val);
        }
        pos = val_start + p_close_rel + "</parameter>".len();
    }

    let arguments = serde_json::to_string(&Value::Object(args)).unwrap_or_else(|_| "{}".into());
    Some((name.to_string(), arguments, close_end))
}

/// Recovers `<tool_call>...</tool_call>` blocks (Qwen/Hermes JSON OR Qwen3-Coder `<function=...>`)
/// outside Markdown code fences.
fn recover_qwen_tool_calls(
    text: &str,
    offered_schemas: &[ToolSchema],
) -> Option<(String, Vec<ToolCallRecord>)> {
    if !text.contains(OPEN_TOOL_CALL) {
        return None;
    }
    let fences = fenced_code_ranges(text);
    let mut calls = Vec::new();
    let mut strip_spans = Vec::new();
    let mut cursor = 0usize;

    while let Some(rel) = text.get(cursor..)?.find(OPEN_TOOL_CALL) {
        let start = cursor + rel;
        if inside_ranges(start, &fences) {
            cursor = start + OPEN_TOOL_CALL.len();
            continue;
        }
        let body_start = start + OPEN_TOOL_CALL.len();
        let Some(close_rel) = text.get(body_start..)?.find(CLOSE_TOOL_CALL) else {
            break;
        };
        let body = text[body_start..body_start + close_rel].trim();
        let block_end = body_start + close_rel + CLOSE_TOOL_CALL.len();
        let mut recovered_any = false;

        if let Ok(val) = serde_json::from_str::<Value>(body) {
            if let Some((name, arguments)) = parse_json_tool_call_obj(&val, offered_schemas) {
                let idx = calls.len();
                calls.push(ToolCallRecord {
                    id: format!("call_tc_{idx}_{name}"),
                    name,
                    arguments,
                    thought_signature: None,
                    responses_reasoning_items: None,
                });
                recovered_any = true;
            } else if let Some(arr) = val.as_array() {
                for item in arr {
                    if let Some((name, arguments)) =
                        parse_json_tool_call_obj(item, offered_schemas)
                    {
                        let idx = calls.len();
                        calls.push(ToolCallRecord {
                            id: format!("call_tc_{idx}_{name}"),
                            name,
                            arguments,
                            thought_signature: None,
                            responses_reasoning_items: None,
                        });
                        recovered_any = true;
                    }
                }
            }
        } else if body.contains(OPEN_FUNCTION_EQ) {
            let mut inner = 0usize;
            while let Some(f_rel) = body.get(inner..)?.find(OPEN_FUNCTION_EQ) {
                let f_pos = inner + f_rel;
                if let Some((name, arguments, f_end)) =
                    parse_function_eq_block(body, f_pos, offered_schemas)
                {
                    let idx = calls.len();
                    calls.push(ToolCallRecord {
                        id: format!("call_tc_{idx}_{name}"),
                        name,
                        arguments,
                        thought_signature: None,
                        responses_reasoning_items: None,
                    });
                    recovered_any = true;
                    inner = f_end;
                } else {
                    inner = f_pos + OPEN_FUNCTION_EQ.len();
                }
            }
        }

        if recovered_any {
            strip_spans.push((start, block_end));
        }
        cursor = block_end;
    }

    if calls.is_empty() {
        return None;
    }
    Some((strip_spans_from_text(text, &strip_spans), calls))
}

/// Recovers Mistral `[TOOL_CALLS] [{"name":"...","arguments":{...}}]` blocks outside code fences.
fn recover_mistral_tool_calls(
    text: &str,
    offered_schemas: &[ToolSchema],
) -> Option<(String, Vec<ToolCallRecord>)> {
    if !text.contains(OPEN_MISTRAL) {
        return None;
    }
    let fences = fenced_code_ranges(text);
    let mut calls = Vec::new();
    let mut strip_spans = Vec::new();
    let mut cursor = 0usize;

    while let Some(rel) = text.get(cursor..)?.find(OPEN_MISTRAL) {
        let start = cursor + rel;
        if inside_ranges(start, &fences) {
            cursor = start + OPEN_MISTRAL.len();
            continue;
        }
        let after_tag = start + OPEN_MISTRAL.len();
        let rest = &text[after_tag..];
        let ws = rest.len() - rest.trim_start().len();
        let json_start = after_tag + ws;
        let json_slice = &text[json_start..];

        let mut de = serde_json::Deserializer::from_str(json_slice).into_iter::<Value>();
        if let Some(Ok(val)) = de.next() {
            let consumed = de.byte_offset();
            let block_end = json_start + consumed;
            let mut recovered_any = false;
            if let Some(arr) = val.as_array() {
                for item in arr {
                    if let Some((name, arguments)) =
                        parse_json_tool_call_obj(item, offered_schemas)
                    {
                        let idx = calls.len();
                        calls.push(ToolCallRecord {
                            id: format!("call_mistral_{idx}_{name}"),
                            name,
                            arguments,
                            thought_signature: None,
                            responses_reasoning_items: None,
                        });
                        recovered_any = true;
                    }
                }
            } else if let Some((name, arguments)) = parse_json_tool_call_obj(&val, offered_schemas)
            {
                let idx = calls.len();
                calls.push(ToolCallRecord {
                    id: format!("call_mistral_{idx}_{name}"),
                    name,
                    arguments,
                    thought_signature: None,
                    responses_reasoning_items: None,
                });
                recovered_any = true;
            }
            if recovered_any {
                strip_spans.push((start, block_end));
                cursor = block_end;
                continue;
            }
        }
        cursor = after_tag;
    }

    if calls.is_empty() {
        return None;
    }
    Some((strip_spans_from_text(text, &strip_spans), calls))
}

/// Recovers bare `<function=name><parameter=k>v</parameter></function>` blocks outside code fences.
fn recover_bare_function_eq_calls(
    text: &str,
    offered_schemas: &[ToolSchema],
) -> Option<(String, Vec<ToolCallRecord>)> {
    if !text.contains(OPEN_FUNCTION_EQ) {
        return None;
    }
    let fences = fenced_code_ranges(text);
    let mut calls = Vec::new();
    let mut strip_spans = Vec::new();
    let mut cursor = 0usize;

    while let Some(rel) = text.get(cursor..)?.find(OPEN_FUNCTION_EQ) {
        let start = cursor + rel;
        if inside_ranges(start, &fences) {
            cursor = start + OPEN_FUNCTION_EQ.len();
            continue;
        }
        if let Some((name, arguments, end)) = parse_function_eq_block(text, start, offered_schemas)
        {
            let idx = calls.len();
            calls.push(ToolCallRecord {
                id: format!("call_fn_{idx}_{name}"),
                name,
                arguments,
                thought_signature: None,
                responses_reasoning_items: None,
            });
            strip_spans.push((start, end));
            cursor = end;
        } else {
            cursor = start + OPEN_FUNCTION_EQ.len();
        }
    }

    if calls.is_empty() {
        return None;
    }
    Some((strip_spans_from_text(text, &strip_spans), calls))
}

/// Unified fallback recovery across DSML, Qwen `<tool_call>`, Mistral `[TOOL_CALLS]`,
/// and Llama/Qwen3-Coder `<function=name>` formats. Only accepts tool names present
/// in `offered_schemas` and ignores blocks inside Markdown code fences.
pub fn recover_text_tool_calls(
    text: &str,
    offered_schemas: &[ToolSchema],
) -> Option<(String, Vec<ToolCallRecord>)> {
    if offered_schemas.is_empty() || !contains_text_tool_call_marker(text) {
        return None;
    }
    if let Some(res) = recover_dsml_tool_calls(text, offered_schemas) {
        return Some(res);
    }
    if let Some(res) = recover_qwen_tool_calls(text, offered_schemas) {
        return Some(res);
    }
    if let Some(res) = recover_mistral_tool_calls(text, offered_schemas) {
        return Some(res);
    }
    recover_bare_function_eq_calls(text, offered_schemas)
}

const STREAM_OPEN_MARKERS: &[&str] = &[
    OPEN_FULLWIDTH,
    OPEN_ASCII,
    OPEN_TOOL_CALL,
    OPEN_MISTRAL,
    OPEN_FUNCTION_EQ,
];

/// Lightweight streaming filter that withholds raw text-encoded tool-call markup
/// (`<｜DSML｜`, `<|DSML|`, `<tool_call>`, `[TOOL_CALLS]`, `<function=`) from
/// `TurnEvent::TextDelta` while tools are offered so users never see raw markup
/// flash in the chat bubble before tool execution starts.
pub struct TextToolCallStreamFilter {
    pending: String,
    in_code_fence: bool,
    suppressing: bool,
}

pub type DsmlStreamFilter = TextToolCallStreamFilter;

impl TextToolCallStreamFilter {
    pub fn new() -> Self {
        Self {
            pending: String::new(),
            in_code_fence: false,
            suppressing: false,
        }
    }

    pub fn push(&mut self, chunk: &str) -> Option<String> {
        if self.suppressing || chunk.is_empty() {
            return None;
        }
        self.pending.push_str(chunk);
        let mut out = String::new();
        loop {
            if let Some(fence_pos) = self.pending.find("```") {
                if !self.in_code_fence
                    && let Some(marker_pos) = find_earliest_open_marker(&self.pending[..fence_pos])
                {
                    out.push_str(&self.pending[..marker_pos]);
                    self.pending.clear();
                    self.suppressing = true;
                    break;
                }
                let after = fence_pos + 3;
                out.push_str(&self.pending[..after]);
                self.pending.drain(..after);
                self.in_code_fence = !self.in_code_fence;
                continue;
            }

            if self.in_code_fence {
                let keep = partial_suffix_len(&self.pending, &["```"]);
                let emit = self.pending.len().saturating_sub(keep);
                if emit > 0 {
                    out.push_str(&self.pending[..emit]);
                    self.pending.drain(..emit);
                }
                break;
            }

            if let Some(marker_pos) = find_earliest_open_marker(&self.pending) {
                out.push_str(&self.pending[..marker_pos]);
                self.pending.clear();
                self.suppressing = true;
                break;
            }

            let candidates = [
                OPEN_FULLWIDTH,
                OPEN_ASCII,
                OPEN_TOOL_CALL,
                OPEN_MISTRAL,
                OPEN_FUNCTION_EQ,
                "```",
            ];
            let keep = partial_suffix_len(&self.pending, &candidates);
            let emit = self.pending.len().saturating_sub(keep);
            if emit > 0 {
                out.push_str(&self.pending[..emit]);
                self.pending.drain(..emit);
            }
            break;
        }
        (!out.is_empty()).then_some(out)
    }

    pub fn finish(&mut self) -> Option<String> {
        if self.suppressing || self.pending.is_empty() {
            self.pending.clear();
            return None;
        }
        Some(std::mem::take(&mut self.pending))
    }
}

fn find_earliest_open_marker(s: &str) -> Option<usize> {
    STREAM_OPEN_MARKERS
        .iter()
        .filter_map(|m| s.find(m))
        .min()
}

fn partial_suffix_len(haystack: &str, patterns: &[&str]) -> usize {
    let bytes = haystack.as_bytes();
    let mut best = 0usize;
    for pat in patterns {
        let p = pat.as_bytes();
        let max_len = (p.len().saturating_sub(1)).min(bytes.len());
        for len in (best + 1..=max_len).rev() {
            if bytes[bytes.len() - len..] == p[..len] {
                best = len;
                break;
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_schemas() -> Vec<ToolSchema> {
        vec![
            ToolSchema {
                name: "fs_search".into(),
                description: "Search files".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "path": { "type": "string" },
                        "regex": { "type": "boolean" },
                        "limit": { "type": "integer" }
                    }
                }),
            },
            ToolSchema {
                name: "fs_read".into(),
                description: "Read file".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" }
                    }
                }),
            },
        ]
    }

    #[test]
    fn recovers_real_deepseek_dsml_calls_with_spaces_regex_and_typed_params() {
        let raw = r#"<｜DSML｜ calls> <｜DSML｜ invoke name="fs_search"> <｜DSML｜ parameter name="pattern" string="true">^(async )?function |^  const |ipcMain.(on|handle)('</｜DSML｜ parameter> <｜DSML｜ parameter name="path" string="true">E:\AntiGravity-Projects\Jarvis\client\electron\main.cjs</｜DSML｜ parameter> <｜DSML｜ parameter name="regex" string="false">true</｜DSML｜ parameter> <｜DSML｜ parameter name="max_results" string="false">80</｜DSML｜ parameter> </｜DSML｜ invoke> <｜DSML｜ invoke name="fs_search"> <｜DSML｜ parameter name="pattern" string="true">^(const |function |export )|useEffect|.on('</｜DSML｜ parameter> <｜DSML｜ parameter name="path" string="true">E:\AntiGravity-Projects\Jarvis\client\src\App.tsx</｜DSML｜ parameter> <｜DSML｜ parameter name="regex" string="false">true</｜DSML｜ parameter> <｜DSML｜ parameter name="max_results" string="false">80</｜DSML｜ parameter> </｜DSML｜ invoke> <｜DSML｜ invoke name="fs_read"> <｜DSML｜ parameter name="path" string="true">E:\AntiGravity-Projects\Jarvis\config.json</｜DSML｜ parameter> </｜DSML｜ invoke> <｜DSML｜ invoke name="fs_read"> <｜DSML｜ parameter name="path" string="true">E:\AntiGravity-Projects\Jarvis\client\package.json</｜DSML｜ parameter> </｜DSML｜ invoke> </｜DSML｜ calls>"#;
        let (cleaned, calls) =
            recover_text_tool_calls(raw, &sample_schemas()).expect("should recover DSML calls");
        assert!(cleaned.is_empty());
        assert_eq!(calls.len(), 4);

        assert_eq!(calls[0].name, "fs_search");
        let a0: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(
            a0["pattern"],
            "^(async )?function |^  const |ipcMain.(on|handle)('"
        );
        assert_eq!(
            a0["path"],
            r"E:\AntiGravity-Projects\Jarvis\client\electron\main.cjs"
        );
        assert_eq!(a0["regex"], json!(true));
        assert_eq!(a0["max_results"], json!(80));

        assert_eq!(calls[2].name, "fs_read");
        let a2: Value = serde_json::from_str(&calls[2].arguments).unwrap();
        assert_eq!(a2["path"], r"E:\AntiGravity-Projects\Jarvis\config.json");
    }

    #[test]
    fn recovers_canonical_function_calls_and_preserves_leading_prose() {
        let raw = "Let me check that file first.\n<｜DSML｜function_calls>\n<｜DSML｜invoke name=\"fs_read\">\n<｜DSML｜parameter name=\"path\" string=\"true\">C:\\test\\a.txt</｜DSML｜parameter>\n</｜DSML｜invoke>\n</｜DSML｜function_calls>";
        let (cleaned, calls) =
            recover_text_tool_calls(raw, &sample_schemas()).expect("should recover");
        assert_eq!(cleaned, "Let me check that file first.");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "fs_read");
        let a: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(a["path"], r"C:\test\a.txt");
    }

    #[test]
    fn recovers_qwen_json_mistral_and_xml_function_calls() {
        let qwen = "Checking.\n<tool_call>\n{\"name\":\"fs_read\",\"arguments\":{\"path\":\"a.txt\"}}\n</tool_call>";
        let (cleaned, calls) = recover_text_tool_calls(qwen, &sample_schemas()).unwrap();
        assert_eq!(cleaned, "Checking.");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "fs_read");
        assert_eq!(
            serde_json::from_str::<Value>(&calls[0].arguments).unwrap()["path"],
            "a.txt"
        );

        let mistral = r#"[TOOL_CALLS] [{"name":"fs_read","arguments":{"path":"b.txt"}},{"name":"fs_search","arguments":{"query":"foo","regex":true}}]"#;
        let (cleaned, calls) = recover_text_tool_calls(mistral, &sample_schemas()).unwrap();
        assert!(cleaned.is_empty());
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].name, "fs_search");

        let qwen_xml = "<tool_call>\n<function=fs_search>\n<parameter=query>\nfn main\n</parameter>\n<parameter=regex>\ntrue\n</parameter>\n<parameter=limit>\n15\n</parameter>\n</function>\n</tool_call>";
        let (cleaned, calls) = recover_text_tool_calls(qwen_xml, &sample_schemas()).unwrap();
        assert!(cleaned.is_empty());
        assert_eq!(calls.len(), 1);
        let args: Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(args["query"], "fn main");
        assert_eq!(args["regex"], json!(true));
        assert_eq!(args["limit"], json!(15));
    }

    #[test]
    fn ignores_unknown_tools_and_fenced_examples() {
        let fenced = "Example:\n```xml\n<｜DSML｜ calls><｜DSML｜ invoke name=\"fs_read\"><｜DSML｜ parameter name=\"path\" string=\"true\">a</｜DSML｜ parameter></｜DSML｜ invoke></｜DSML｜ calls>\n```";
        assert!(recover_text_tool_calls(fenced, &sample_schemas()).is_none());

        let unknown = "<|DSML|calls><|DSML|invoke name=\"unknown_tool\"><|DSML|parameter name=\"x\" string=\"true\">1</|DSML|parameter></|DSML|invoke></|DSML|calls>";
        assert!(recover_text_tool_calls(unknown, &sample_schemas()).is_none());

        let qwen_fenced = "```xml\n<tool_call>{\"name\":\"fs_read\",\"arguments\":{\"path\":\"a\"}}</tool_call>\n```";
        assert!(recover_text_tool_calls(qwen_fenced, &sample_schemas()).is_none());
    }

    #[test]
    fn stream_filter_hides_split_markup_but_preserves_prose_and_code_fences() {
        let mut f = TextToolCallStreamFilter::new();
        let mut visible = String::new();
        for piece in [
            "Checking ",
            "now.\n<",
            "\u{FF5C}DS",
            "ML\u{FF5C} calls><\u{FF5C}DSML\u{FF5C} invoke name=\"fs_read\">",
        ] {
            if let Some(s) = f.push(piece) {
                visible.push_str(&s);
            }
        }
        if let Some(s) = f.finish() {
            visible.push_str(&s);
        }
        assert_eq!(visible, "Checking now.\n");

        let mut f2 = TextToolCallStreamFilter::new();
        let fenced = "Doc:\n```xml\n<tool_call>{\"name\":\"fs_read\"}</tool_call>\n```\nDone.";
        let mut out2 = String::new();
        if let Some(s) = f2.push(fenced) {
            out2.push_str(&s);
        }
        if let Some(s) = f2.finish() {
            out2.push_str(&s);
        }
        assert_eq!(out2, fenced);
    }
}
