use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use gestu_llm::stream::ToolSchema;
use gestu_storage::models::{CommitmentBasis, CommitmentStatus, MemoryCategory, TaskTrigger};
use gestu_storage::tasks::AddTaskResult;
use gestu_storage::{CronExpression, DailyMemoryLogStore};
use serde_json::{Value, json};
use url::{Host, Url};

use crate::gates::{DestructiveActionType, PlanApprovalDecision};
use crate::registry::{Tool, ToolContext, ToolEffect};
use crate::tool_results::{DEFAULT_READ_RESULT_LENGTH, ToolResultStore};

// --- SSRF Validation ---

const MAX_REDIRECT_HOPS: usize = 5;
const MAX_FETCH_BODY_BYTES: usize = 1024 * 1024; // 1 MiB
const MAX_SEARCH_RESULTS: usize = 5;

fn no_redirect_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

pub fn validate_public_http_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|e| format!("Invalid URL: {e}"))?;
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(format!("Unsupported URL scheme: {other}")),
    }
    match url.host() {
        Some(Host::Ipv4(v4)) => {
            if is_private_or_reserved_ip(IpAddr::V4(v4)) {
                return Err(format!("Access to private/reserved IP '{v4}' is blocked"));
            }
        }
        Some(Host::Ipv6(v6)) => {
            if is_private_or_reserved_ip(IpAddr::V6(v6)) {
                return Err(format!("Access to private/reserved IP '{v6}' is blocked"));
            }
        }
        Some(Host::Domain(domain)) => {
            if is_forbidden_hostname(domain) {
                return Err(format!(
                    "Access to local/metadata host '{domain}' is blocked"
                ));
            }
            if let Ok(ip) = domain.parse::<IpAddr>()
                && is_private_or_reserved_ip(ip)
            {
                return Err(format!("Access to private/reserved IP '{ip}' is blocked"));
            }
        }
        None => return Err("URL has no host".to_string()),
    }
    Ok(url)
}

pub async fn validate_and_resolve_public_url(raw: &str) -> Result<(Url, Vec<SocketAddr>), String> {
    let url = validate_public_http_url(raw)?;
    let host = url
        .host_str()
        .ok_or_else(|| "URL missing host".to_string())?
        .trim_matches(['[', ']']);
    let port = url.port_or_known_default().unwrap_or(443);

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("DNS resolution failed for '{host}': {e}"))?
        .collect();

    if addrs.is_empty() {
        return Err(format!("DNS resolution returned no addresses for '{host}'"));
    }

    for addr in &addrs {
        if is_private_or_reserved_ip(addr.ip()) {
            return Err(format!(
                "DNS resolved to blocked private/reserved IP: {}",
                addr.ip()
            ));
        }
    }

    Ok((url, addrs))
}

fn is_forbidden_hostname(host: &str) -> bool {
    let lower = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower == "metadata.google.internal"
}

pub fn is_private_or_reserved_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_private_v4(mapped);
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00 // fc00::/7 ULA
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || (v6.segments()[0] == 0x2001 && v6.segments()[1] == 0x0db8) // 2001:db8::/32 docs
        }
    }
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
    let oct = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (oct[0] == 100 && (64..=127).contains(&oct[1])) // CGNAT 100.64.0.0/10
        || oct[0] == 0
        || (oct[0] == 169 && oct[1] == 254)
        || ip == Ipv4Addr::new(169, 254, 169, 254)
        || (oct[0] == 192 && oct[1] == 0 && (oct[2] == 0 || oct[2] == 2))
        || (oct[0] == 198 && (oct[1] == 18 || oct[1] == 19 || oct[1] == 51))
        || (oct[0] == 203 && oct[1] == 0 && oct[2] == 113)
        || oct[0] >= 224
}

// --- Built-in Common Tools ---

pub struct GetCurrentTimeTool;
impl Tool for GetCurrentTimeTool {
    fn id(&self) -> &'static str {
        "get_current_time"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Returns the current local and UTC date/time.".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }
    fn execute<'a>(
        &'a self,
        _args: Value,
        _ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let now_utc = Utc::now();
            let now_local = Local::now();
            json!({
                "success": true,
                "local": now_local.to_rfc3339(),
                "utc": now_utc.to_rfc3339(),
                "epoch_ms": now_utc.timestamp_millis(),
            })
        })
    }
}

pub struct CalculateTool;
impl Tool for CalculateTool {
    fn id(&self) -> &'static str {
        "calculate"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Evaluate a math/arithmetic expression (+, -, *, /, %, ^, **, parentheses, sqrt, pow, min, max, abs, round, floor, ceil, log, ln, log10, exp, pi, e).".into(),
            parameters: json!({
                "type": "object",
                "properties": { "expression": { "type": "string", "description": "Math expression, e.g. 10000*(1+0.06)^20" } },
                "required": ["expression"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        _ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(expr) = args.get("expression").and_then(|v| v.as_str()) else {
                return json!({ "success": false, "error": "expression is required" });
            };
            match eval_arith(expr) {
                Ok(res) if res.is_finite() => json!({ "success": true, "result": res }),
                Ok(_) => json!({ "success": false, "error": "Result is not finite (NaN or Inf)" }),
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

fn eval_arith(input: &str) -> Result<f64, String> {
    let chars: Vec<char> = input.chars().filter(|c| !c.is_whitespace()).collect();
    let mut pos = 0usize;
    let val = parse_expr(&chars, &mut pos)?;
    if pos < chars.len() {
        return Err(format!("Unexpected character '{}'", chars[pos]));
    }
    Ok(val)
}

fn parse_expr(chars: &[char], pos: &mut usize) -> Result<f64, String> {
    let mut left = parse_term(chars, pos)?;
    while *pos < chars.len() {
        match chars[*pos] {
            '+' => {
                *pos += 1;
                left += parse_term(chars, pos)?;
            }
            '-' => {
                *pos += 1;
                left -= parse_term(chars, pos)?;
            }
            _ => break,
        }
    }
    Ok(left)
}

fn parse_term(chars: &[char], pos: &mut usize) -> Result<f64, String> {
    let mut left = parse_power(chars, pos)?;
    while *pos < chars.len() {
        match chars[*pos] {
            '*' if chars.get(*pos + 1) != Some(&'*') => {
                *pos += 1;
                left *= parse_power(chars, pos)?;
            }
            '/' => {
                *pos += 1;
                let r = parse_power(chars, pos)?;
                if r == 0.0 {
                    return Err("Division by zero".into());
                }
                left /= r;
            }
            '%' => {
                *pos += 1;
                let r = parse_power(chars, pos)?;
                if r == 0.0 {
                    return Err("Modulo by zero".into());
                }
                left %= r;
            }
            _ => break,
        }
    }
    Ok(left)
}

fn parse_power(chars: &[char], pos: &mut usize) -> Result<f64, String> {
    let base = parse_unary(chars, pos)?;
    if *pos < chars.len() {
        if chars[*pos] == '^' {
            *pos += 1;
            let exp = parse_power(chars, pos)?;
            return Ok(base.powf(exp));
        }
        if chars[*pos] == '*' && chars.get(*pos + 1) == Some(&'*') {
            *pos += 2;
            let exp = parse_power(chars, pos)?;
            return Ok(base.powf(exp));
        }
    }
    Ok(base)
}

fn parse_unary(chars: &[char], pos: &mut usize) -> Result<f64, String> {
    if *pos >= chars.len() {
        return Err("Unexpected end of expression".into());
    }
    if chars[*pos] == '-' {
        *pos += 1;
        return Ok(-parse_power(chars, pos)?);
    }
    if chars[*pos] == '+' {
        *pos += 1;
        return parse_unary(chars, pos);
    }
    parse_primary(chars, pos)
}

fn parse_primary(chars: &[char], pos: &mut usize) -> Result<f64, String> {
    if *pos >= chars.len() {
        return Err("Unexpected end of expression".into());
    }
    if chars[*pos] == '(' {
        *pos += 1;
        let v = parse_expr(chars, pos)?;
        if *pos >= chars.len() || chars[*pos] != ')' {
            return Err("Missing closing ')'".into());
        }
        *pos += 1;
        return Ok(v);
    }
    if chars[*pos].is_ascii_alphabetic() || chars[*pos] == '_' {
        let start = *pos;
        while *pos < chars.len()
            && (chars[*pos].is_ascii_alphanumeric() || chars[*pos] == '_' || chars[*pos] == '.')
        {
            *pos += 1;
        }
        let raw_ident: String = chars[start..*pos].iter().collect();
        let ident = raw_ident
            .strip_prefix("Math.")
            .or_else(|| raw_ident.strip_prefix("math."))
            .unwrap_or(&raw_ident)
            .to_ascii_lowercase();
        if *pos < chars.len() && chars[*pos] == '(' {
            *pos += 1;
            let mut args = Vec::new();
            if *pos < chars.len() && chars[*pos] != ')' {
                loop {
                    args.push(parse_expr(chars, pos)?);
                    if *pos < chars.len() && chars[*pos] == ',' {
                        *pos += 1;
                    } else {
                        break;
                    }
                }
            }
            if *pos >= chars.len() || chars[*pos] != ')' {
                return Err(format!("Missing closing ')' for {raw_ident}()"));
            }
            *pos += 1;
            return eval_math_fn(&ident, &args);
        }
        return match ident.as_str() {
            "pi" => Ok(std::f64::consts::PI),
            "e" => Ok(std::f64::consts::E),
            _ => Err(format!("Unknown identifier '{raw_ident}'")),
        };
    }
    let start = *pos;
    while *pos < chars.len() && (chars[*pos].is_ascii_digit() || chars[*pos] == '.') {
        *pos += 1;
    }
    if *pos < chars.len() && (chars[*pos] == 'e' || chars[*pos] == 'E') {
        let e_pos = *pos;
        *pos += 1;
        if *pos < chars.len() && (chars[*pos] == '+' || chars[*pos] == '-') {
            *pos += 1;
        }
        let digit_start = *pos;
        while *pos < chars.len() && chars[*pos].is_ascii_digit() {
            *pos += 1;
        }
        if *pos == digit_start {
            *pos = e_pos;
        }
    }
    if start == *pos {
        return Err(format!("Expected number at '{}'", chars[*pos]));
    }
    let s: String = chars[start..*pos].iter().collect();
    s.parse::<f64>().map_err(|_| format!("Invalid number: {s}"))
}

fn eval_math_fn(name: &str, args: &[f64]) -> Result<f64, String> {
    let need = |n: usize| -> Result<(), String> {
        if args.len() != n {
            Err(format!(
                "{name}() expects {n} argument(s), got {}",
                args.len()
            ))
        } else {
            Ok(())
        }
    };
    match name {
        "sqrt" => {
            need(1)?;
            Ok(args[0].sqrt())
        }
        "abs" => {
            need(1)?;
            Ok(args[0].abs())
        }
        "round" => {
            need(1)?;
            Ok(args[0].round())
        }
        "floor" => {
            need(1)?;
            Ok(args[0].floor())
        }
        "ceil" => {
            need(1)?;
            Ok(args[0].ceil())
        }
        "ln" | "log" => {
            need(1)?;
            Ok(args[0].ln())
        }
        "log10" => {
            need(1)?;
            Ok(args[0].log10())
        }
        "log2" => {
            need(1)?;
            Ok(args[0].log2())
        }
        "exp" => {
            need(1)?;
            Ok(args[0].exp())
        }
        "sin" => {
            need(1)?;
            Ok(args[0].sin())
        }
        "cos" => {
            need(1)?;
            Ok(args[0].cos())
        }
        "tan" => {
            need(1)?;
            Ok(args[0].tan())
        }
        "pow" => {
            need(2)?;
            Ok(args[0].powf(args[1]))
        }
        "min" => {
            if args.is_empty() {
                return Err("min() expects at least 1 argument".into());
            }
            Ok(args.iter().copied().fold(f64::INFINITY, f64::min))
        }
        "max" => {
            if args.is_empty() {
                return Err("max() expects at least 1 argument".into());
            }
            Ok(args.iter().copied().fold(f64::NEG_INFINITY, f64::max))
        }
        _ => Err(format!("Unknown function '{name}'")),
    }
}

pub(crate) async fn fetch_with_validated_redirects<F, Fut>(
    client: &reqwest::Client,
    initial_url: &str,
    max_redirects: usize,
    enforce_remote_ip: bool,
    mut validate_hop: F,
) -> Result<(u16, String, Url), String>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Url, String>>,
{
    let mut current_raw = initial_url.trim().to_string();
    let mut hops = 0usize;

    loop {
        let current_url = validate_hop(current_raw).await?;
        let mut resp = client
            .get(current_url.clone())
            .send()
            .await
            .map_err(|e| e.to_string())?;

        if enforce_remote_ip
            && let Some(remote) = resp.remote_addr()
            && is_private_or_reserved_ip(remote.ip())
        {
            return Err(format!(
                "Blocked private/reserved remote peer IP: {}",
                remote.ip()
            ));
        }

        let status = resp.status();
        if status.is_redirection() {
            let Some(loc_header) = resp.headers().get(reqwest::header::LOCATION) else {
                let body = read_capped_response_body(&mut resp, MAX_FETCH_BODY_BYTES).await;
                return Ok((status.as_u16(), body, current_url));
            };
            if hops >= max_redirects {
                return Err(format!("Too many redirects (max {max_redirects})"));
            }
            let loc_str = loc_header
                .to_str()
                .map_err(|_| "Invalid non-ASCII redirect Location header".to_string())?
                .trim();
            let next_url = current_url
                .join(loc_str)
                .map_err(|e| format!("Invalid redirect URL '{loc_str}': {e}"))?;
            hops += 1;
            current_raw = next_url.into();
            continue;
        }

        let body = read_capped_response_body(&mut resp, MAX_FETCH_BODY_BYTES).await;
        return Ok((status.as_u16(), body, current_url));
    }
}

async fn read_capped_response_body(resp: &mut reqwest::Response, max_bytes: usize) -> String {
    let mut buf = Vec::new();
    while let Ok(Some(chunk)) = resp.chunk().await {
        if buf.len() >= max_bytes {
            break;
        }
        let remaining = max_bytes - buf.len();
        let take = remaining.min(chunk.len());
        buf.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

pub struct WebFetchTool;
impl Tool for WebFetchTool {
    fn id(&self) -> &'static str {
        "web_fetch"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Fetch the text content of a public HTTP/HTTPS web page (private/local IPs blocked).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "max_chars": { "type": "integer", "description": "Optional character cap (default 15000)" }
                },
                "required": ["url"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if ctx.settings.total_privacy_mode() {
                return json!({
                    "success": false,
                    "error": "Blocked by Total Privacy Mode: outbound web requests are disabled."
                });
            }
            let Some(raw_url) = args.get("url").and_then(|v| v.as_str()) else {
                return json!({ "success": false, "error": "url is required" });
            };
            let max_chars = args
                .get("max_chars")
                .and_then(|v| v.as_u64())
                .unwrap_or(15_000)
                .clamp(500, 40_000) as usize;

            let fetch_res = fetch_with_validated_redirects(
                no_redirect_http_client(),
                raw_url,
                MAX_REDIRECT_HOPS,
                true,
                |hop_url| async move {
                    let (validated, _addrs) = validate_and_resolve_public_url(&hop_url).await?;
                    Ok(validated)
                },
            )
            .await;

            match fetch_res {
                Ok((status, body, final_url)) => {
                    let stripped = strip_html_tags(&body);
                    let truncated: String = stripped.chars().take(max_chars).collect();
                    json!({
                        "success": (200..400).contains(&status),
                        "status": status,
                        "url": final_url.as_str(),
                        "content": truncated,
                    })
                }
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

pub struct WebSearchTool;
impl Tool for WebSearchTool {
    fn id(&self) -> &'static str {
        "web_search"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Search the web for current or time-sensitive facts (news, prices, weather, lookups); returns titles, URLs, snippets.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" }
                },
                "required": ["query"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if ctx.settings.total_privacy_mode() {
                return json!({
                    "success": false,
                    "error": "Blocked by Total Privacy Mode: web search is disabled."
                });
            }
            let Some(query) = args
                .get("query")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return json!({ "success": false, "error": "Query is required" });
            };

            let encoded = encode_url_query_component(query);
            let url = format!("https://lite.duckduckgo.com/lite/?q={encoded}");
            let resp = match ctx
                .http_client
                .get(&url)
                .header(
                    reqwest::header::USER_AGENT,
                    "Mozilla/5.0 (compatible; Gestu/1.0)",
                )
                .timeout(Duration::from_secs(30))
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    return json!({ "success": false, "error": format!("Search failed: {e}") });
                }
            };

            let status = resp.status();
            let status_code = status.as_u16();
            let reason = status.canonical_reason().unwrap_or("");
            let mut resp = resp;
            let html = read_capped_response_body(&mut resp, MAX_FETCH_BODY_BYTES).await;
            interpret_ddg_response(status_code, reason, &html)
        })
    }
}

pub(crate) fn interpret_ddg_response(status_code: u16, status_reason: &str, html: &str) -> Value {
    if status_code == 202 || looks_like_ddg_challenge(html) {
        return json!({
            "success": false,
            "error": format!(
                "Web search was temporarily rate-limited or blocked by a bot check (HTTP {status_code}). Try again shortly or use web_fetch if you already have a URL."
            ),
        });
    }
    if !(200..=299).contains(&status_code) {
        return json!({
            "success": false,
            "error": format!("Web search failed with HTTP {status_code} ({status_reason})."),
        });
    }
    let results = parse_ddg_results(html);
    if results.is_empty() {
        json!({
            "success": true,
            "results": [],
            "message": "No results found",
        })
    } else {
        json!({
            "success": true,
            "results": results,
        })
    }
}

fn looks_like_ddg_challenge(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.contains("anomaly-modal")
        || lower.contains("challenge-form")
        || lower.contains("bots use duckduckgo")
        || lower.contains("select all squares")
        || lower.contains("cc=botnet")
}

fn parse_ddg_results(html: &str) -> Vec<Value> {
    let links = find_elements_with_class(html, "a", "result-link");
    let snippets = find_elements_with_class(html, "td", "result-snippet");

    let mut results = Vec::new();
    for (i, (open_tag, inner_title)) in links.iter().enumerate() {
        if results.len() >= MAX_SEARCH_RESULTS {
            break;
        }
        let Some(href) = extract_html_attr(open_tag, "href") else {
            continue;
        };
        let title = decode_ddg_text(inner_title);
        let snippet = snippets
            .get(i)
            .map(|(_, s)| decode_ddg_text(s))
            .unwrap_or_default();
        let url = extract_ddg_url_from_redirect(&href);

        if !url.trim().is_empty() && !title.trim().is_empty() {
            results.push(json!({
                "title": title,
                "url": url,
                "snippet": snippet,
            }));
        }
    }
    results
}

fn find_elements_with_class<'a>(
    html: &'a str,
    tag_name: &str,
    required_class: &str,
) -> Vec<(&'a str, &'a str)> {
    let mut out = Vec::new();
    let lower = html.to_ascii_lowercase();
    let open_pat = format!("<{tag_name}");
    let close_pat = format!("</{tag_name}>");
    let mut pos = 0usize;

    while pos < lower.len() {
        let Some(rel) = lower[pos..].find(&open_pat) else {
            break;
        };
        let start = pos + rel;
        let after_tag = start + open_pat.len();
        // Ensure tag boundary (whitespace after tag name)
        if !lower[after_tag..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_whitespace())
        {
            pos = after_tag;
            continue;
        }
        // Find end of opening tag `>`, respecting quoted attribute values
        let Some(tag_end) = find_tag_close(&html[start..]) else {
            break;
        };
        let open_end = start + tag_end + 1;
        let open_tag = &html[start..open_end];
        let has_class = extract_html_attr(open_tag, "class")
            .is_some_and(|cls| cls.split_whitespace().any(|c| c == required_class));

        if !has_class {
            pos = open_end;
            continue;
        }

        let Some(close_rel) = lower[open_end..].find(&close_pat) else {
            break;
        };
        let inner = &html[open_end..open_end + close_rel];
        out.push((open_tag, inner));
        pos = open_end + close_rel + close_pat.len();
    }

    out
}

fn find_tag_close(slice: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (i, &b) in slice.as_bytes().iter().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            None => {}
        }
    }
    None
}

fn extract_html_attr(open_tag: &str, attr_name: &str) -> Option<String> {
    let bytes = open_tag.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // Skip until whitespace preceding an attribute name
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            if bytes[i] == b'"' || bytes[i] == b'\'' {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
            }
            i += 1;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_')
        {
            i += 1;
        }
        let name = &open_tag[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
                let q = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                let v = &open_tag[val_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                v
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                &open_tag[val_start..i]
            };
            if name.eq_ignore_ascii_case(attr_name) {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn extract_ddg_url_from_redirect(href: &str) -> String {
    let unescaped = href.replace("&amp;", "&");
    if let Some(pos) = unescaped.find("uddg=") {
        let rest = &unescaped[pos + 5..];
        let encoded = rest.split('&').next().unwrap_or(rest);
        return percent_decode_url_component(encoded);
    }
    if unescaped.starts_with("//") {
        format!("https:{unescaped}")
    } else {
        unescaped
    }
}

fn percent_decode_url_component(encoded: &str) -> String {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_ddg_text(raw: &str) -> String {
    strip_html_tags(raw)
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .trim()
        .to_string()
}

pub(crate) fn encode_url_query_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~') {
            out.push(ch);
        } else if ch == ' ' {
            out.push('+');
        } else {
            let mut utf8 = [0u8; 4];
            for b in ch.encode_utf8(&mut utf8).as_bytes() {
                out.push('%');
                out.push_str(&format!("{b:02X}"));
            }
        }
    }
    out
}

fn decode_basic_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
}

/// Extracts readable plain text from HTML, skipping non-visible elements (`<script>`, `<style>`,
/// `<noscript>`, `<svg>`, `<template>`, and HTML comments) so `web_fetch` returns real page text
/// instead of inline JavaScript/CSS/JSON-LD boilerplate.
fn strip_html_tags(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = String::with_capacity(len.min(32_768));
    let mut last_ws = true;

    let push_space = |out: &mut String, last_ws: &mut bool| {
        if !*last_ws {
            out.push(' ');
            *last_ws = true;
        }
    };

    while i < len {
        if bytes[i] == b'<' {
            // Skip HTML comments: <!-- ... -->
            if bytes[i..].starts_with(b"<!--") {
                if let Some(end) = raw[i + 4..].find("-->") {
                    i = i + 4 + end + 3;
                } else {
                    break;
                }
                continue;
            }
            // Locate closing '>' of tag.
            let Some(rel_end) = raw[i + 1..].find('>') else {
                break;
            };
            let tag_inner = raw[i + 1..i + 1 + rel_end].trim();
            let next_i = i + 1 + rel_end + 1;

            // Extract lowercase tag name (ignoring leading '/' for closing tags).
            let is_closing = tag_inner.starts_with('/');
            let name_src = tag_inner.trim_start_matches('/');
            let tag_name: String = name_src
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == ':')
                .map(|c| c.to_ascii_lowercase())
                .collect();

            // Skip entire body of non-content elements unless self-closing.
            let self_closing = tag_inner.ends_with('/');
            if !is_closing
                && !self_closing
                && matches!(
                    tag_name.as_str(),
                    "script" | "style" | "noscript" | "svg" | "template" | "head"
                )
            {
                let close_needle = format!("</{tag_name}");
                let rest = &raw[next_i..];
                let lower_rest = rest.to_ascii_lowercase();
                if let Some(pos) = lower_rest.find(&close_needle) {
                    let after_close = next_i + pos + close_needle.len();
                    if let Some(gt) = raw[after_close..].find('>') {
                        i = after_close + gt + 1;
                    } else {
                        i = after_close;
                    }
                } else {
                    i = len;
                }
                push_space(&mut out, &mut last_ws);
                continue;
            }

            // Insert a space around block/structural tags so adjacent words never glue together.
            if matches!(
                tag_name.as_str(),
                "p" | "br"
                    | "div"
                    | "li"
                    | "ul"
                    | "ol"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "article"
                    | "section"
                    | "header"
                    | "footer"
                    | "tr"
                    | "td"
                    | "th"
                    | "blockquote"
                    | "pre"
            ) {
                push_space(&mut out, &mut last_ws);
            }
            i = next_i;
            continue;
        }

        // Advance one UTF-8 char outside tags.
        let ch = raw[i..].chars().next().unwrap();
        i += ch.len_utf8();
        if ch.is_whitespace() {
            push_space(&mut out, &mut last_ws);
        } else {
            out.push(ch);
            last_ws = false;
        }
    }

    decode_basic_html_entities(out.trim())
}

// --- Memory Tools ---

/// Hard single-line character cap enforced by `memory_store` and `memory_learn` so always-on
/// system-prompt memories never balloon into multi-paragraph playbooks (which belong in `skill_create`)
/// or dated session transcripts (which belong in `memory_log`).
pub const MAX_MEMORY_TOOL_CONTENT_CHARS: usize = 220;

fn memory_metadata(args: &Value) -> Result<(MemoryCategory, Option<&str>), &'static str> {
    let category = match args.get("category") {
        Some(value) => match value
            .as_str()
            .map(|s| s.trim().to_ascii_uppercase())
            .as_deref()
        {
            Some("GENERAL") => MemoryCategory::General,
            Some("PREFERENCE") => MemoryCategory::Preference,
            Some("LEARNING") => MemoryCategory::Learning,
            Some("ERROR") => MemoryCategory::Error,
            _ => return Err("category must be GENERAL, PREFERENCE, LEARNING or ERROR."),
        },
        None => MemoryCategory::General,
    };
    let source = match args.get("source") {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|s| !s.chars().any(char::is_control))
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.chars().count() <= 120)
                .ok_or("source must be one nonempty line of at most 120 characters.")?,
        ),
    };
    Ok((category, source))
}

fn validate_memory_write(key: &str, raw_content: &str) -> Result<String, String> {
    if key.is_empty() || raw_content.is_empty() {
        return Err("key and content are required".to_string());
    }
    let normalized = raw_content.split_whitespace().collect::<Vec<_>>().join(" ");
    let char_count = normalized.chars().count();
    if raw_content.contains('\n') && char_count > MAX_MEMORY_TOOL_CONTENT_CHARS {
        return Err(format!(
            "Memory content is multi-line and too long ({char_count} chars; max {MAX_MEMORY_TOOL_CONTENT_CHARS} chars, single concise line). \
             Use `skill_create(...)` for multi-step workflows/playbooks (0 always-on prompt tokens until triggered), \
             or `memory_log(...)` for dated session notes/metrics, or shorten to one concise line <= 200 chars."
        ));
    }
    if char_count > MAX_MEMORY_TOOL_CONTENT_CHARS {
        return Err(format!(
            "Memory content is too long ({char_count} chars; max {MAX_MEMORY_TOOL_CONTENT_CHARS} chars). \
             Shorten to a durable 1-line fact (<= 200 chars), OR put multi-step workflows/playbooks in `skill_create(...)` \
             (loaded on demand), OR record dated session details in `memory_log(...)`."
        ));
    }
    Ok(normalized)
}

fn detect_skill_overlap_warning(
    ctx: &ToolContext,
    key: &str,
    content: &str,
    category: MemoryCategory,
) -> Option<String> {
    if category == MemoryCategory::Preference {
        return None;
    }
    let mgr = crate::skills::SkillManager::new(
        ctx.settings.clone(),
        ctx.data_dir.clone(),
        Some(ctx.workspace_dir.clone()),
    );
    let lower_content = content.to_ascii_lowercase();
    for skill in mgr.list_skills().into_iter().filter(|s| s.enabled) {
        if gestu_llm::prompt::memory_key_overlaps_skill(key, &skill.id)
            || lower_content.contains(&format!("skill {}", skill.id))
            || lower_content.contains(&format!("/{}", skill.id))
        {
            return Some(format!(
                "Overlap notice: enabled skill '{}' already covers this domain. Keep workflows/playbooks inside that skill via `skill_create` instead of duplicating them in always-on memory (this entry may be suppressed from the prompt while that skill is installed/active).",
                skill.id
            ));
        }
    }
    None
}

use crate::gates::MemoryConsentOutcome;
use gestu_storage::{
    MemoryConsentClassifier, MemoryConsentQueueStore, MemoryWriteDecision, MemoryWriteRequest,
    MemoryWriteTool,
};

fn memory_error(error: &str) -> Value {
    json!({"success":false, "error":error})
}

async fn approve_memory_change(
    ctx: &ToolContext,
    tool: &dyn Tool,
    key: &str,
    details: &str,
) -> bool {
    let Some(gates) = &ctx.gates else {
        return false;
    };
    if ctx.unattended || !ctx.still_allowed(tool) {
        return false;
    }
    let forget = tool.id() == "memory_forget";
    let expected = if forget {
        MemoryConsentOutcome::Forget
    } else {
        MemoryConsentOutcome::Keep
    };
    gates.memory.request(key, details, forget).await == expected && ctx.still_allowed(tool)
}

async fn propose_memory(
    ctx: &ToolContext,
    tool: &dyn Tool,
    operation: MemoryWriteTool,
    args: Value,
) -> Value {
    if !ctx.still_allowed(tool) {
        return memory_error("Memory writes are disabled.");
    }
    let key = args["key"].as_str().unwrap_or_default().trim();
    let raw = args["content"].as_str().unwrap_or_default().trim();
    let (category, source) = match memory_metadata(&args) {
        Ok(meta) => meta,
        Err(error) => return memory_error(error),
    };
    let content = match validate_memory_write(key, raw) {
        Ok(value) => value,
        Err(error) => return memory_error(&error),
    };
    if key.chars().count() > 120 || key.chars().chain(content.chars()).any(char::is_control) {
        return memory_error("Use a short key (up to 120 characters) and plain text.");
    }
    let request = MemoryWriteRequest {
        tool: operation,
        key: key.into(),
        content,
        category,
        source: source.map(str::to_owned),
    };
    let saved = ctx.memory_store.get_all_memories();
    let previous = request.target(&saved);
    // Model arguments (including source) cannot attest to typed/dictated user input.
    match MemoryConsentClassifier::classify(
        &request,
        &saved,
        ctx.settings.is_memory_writes_enabled(),
        ctx.unattended,
        None,
    ) {
        MemoryWriteDecision::Refuse(code) => return memory_error(code),
        MemoryWriteDecision::Skip => {
            return json!({"success":true,"unchanged":true,"entry":previous});
        }
        MemoryWriteDecision::Queue => {
            let queue = MemoryConsentQueueStore::new(ctx.settings.clone());
            return match queue.enqueue_request(&request, previous) {
                Ok(_) => json!({
                    "success":true, "queued":true, "saved":false,
                    "message":"Pending review in Memory settings. No memory has been saved."
                }),
                Err(error) => memory_error(error),
            };
        }
        MemoryWriteDecision::Ask | MemoryWriteDecision::Write => {}
    }
    let mut details = format!("{category:?} · {}", request.content);
    if let Some(source) = source {
        details.push_str(&format!("\nSource: {source}"));
    }
    if let Some(old) = previous {
        details.push_str(&format!("\nReplaces: {}", old.content));
    }
    if !approve_memory_change(ctx, tool, key, &details).await {
        return memory_error("Memory change was not approved.");
    }
    let entry = match ctx.memory_store.save_approved(&request, previous) {
        Ok(entry) => entry,
        Err(error) => return memory_error(error),
    };
    let mut out = json!({"success":true,"entry":entry});
    if let Some(warning) = detect_skill_overlap_warning(ctx, key, &request.content, category) {
        out["overlap_warning"] = json!(warning);
    }
    out
}

async fn change_existing_memory(ctx: &ToolContext, tool: &dyn Tool, args: Value) -> Value {
    if ctx.unattended || !ctx.still_allowed(tool) {
        return memory_error("This memory change requires interactive approval.");
    }
    let key = args["key"].as_str().unwrap_or_default().trim();
    let Some(entry) = ctx
        .memory_store
        .get_all_memories()
        .into_iter()
        .find(|m| m.key == key)
    else {
        return memory_error("Memory key not found.");
    };
    let forget = tool.id() == "memory_forget";
    let details = if forget {
        format!("{}\nAlso remove matching pending proposals.", entry.content)
    } else {
        format!(
            "Increase the usage count for this memory: {}",
            entry.content
        )
    };
    if !approve_memory_change(ctx, tool, key, &details).await {
        return memory_error("Memory change was not approved.");
    }
    if forget {
        match ctx.memory_store.forget_approved(&entry) {
            Ok(()) => json!({"success":true}),
            Err(error) => memory_error(error),
        }
    } else {
        match ctx.memory_store.reinforce_approved(&entry, false) {
            Ok(entry) => json!({"success":true,"entry":entry}),
            Err(error) => memory_error(error),
        }
    }
}

pub struct MemoryStoreTool;
impl Tool for MemoryStoreTool {
    fn id(&self) -> &'static str {
        "memory_store"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::LocalState
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Store/update a single-line persistent memory (<= 200 chars, max 220). Use `skill_create` for playbooks and `memory_log` for dated outcomes.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string", "description": "Short snake_case key (reuse to update)" },
                    "content": { "type": "string", "description": "1-line fact <= 200 chars (max 220)" },
                    "source": { "type": "string", "description":"Optional source of the fact, one line", "maxLength":120 },
                    "category": { "type": "string", "enum": ["GENERAL", "PREFERENCE", "LEARNING", "ERROR"], "description": "Default GENERAL" }
                },
                "required": ["key", "content"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(propose_memory(ctx, self, MemoryWriteTool::Store, args))
    }
}

/// S37: submit a step-by-step plan for the user's approval before
/// making changes. Blocks on the plan consent gate (deny-by-timeout);
/// the decision text tells the model whether it may proceed.
pub struct SubmitPlanTool;
impl Tool for SubmitPlanTool {
    fn id(&self) -> &'static str {
        "submit_plan"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Submit a step-by-step plan for the user's approval before making changes. Wait for their answer, then follow the approved steps.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "steps": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["title", "steps"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let steps: Vec<String> = args
                .get("steps")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str().map(|s| s.trim().to_string()))
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if title.is_empty() || steps.is_empty() {
                return json!({ "success": false, "error": "title and at least one step are required" });
            }
            let Some(gates) = ctx.gates.clone() else {
                return json!({ "success": false, "error": "Plan approval is unavailable here." });
            };
            match gates.plan.request_plan(title, steps).await {
                PlanApprovalDecision::ApproveOnce => json!({
                    "success": true, "decision": "approved",
                    "message": "Plan approved. Proceed with the steps."
                }),
                PlanApprovalDecision::ApproveWorkspaceForTurn => json!({
                    "success": true, "decision": "approved_workspace",
                    "message": "Plan approved for this workspace turn. Proceed with the steps."
                }),
                PlanApprovalDecision::ApprovedEdited { title, steps } => json!({
                    "success": true, "decision": "approved_edited",
                    "message": format!(
                        "Plan approved with edits. Proceed with the amended plan: {}. Steps: {}",
                        title,
                        steps.join(" | ")
                    )
                }),
                PlanApprovalDecision::Cancel => json!({
                    "success": false, "decision": "cancelled",
                    "message": "Plan was not approved. Do not proceed with these steps."
                }),
            }
        })
    }
}

pub struct MemoryLearnTool;
impl Tool for MemoryLearnTool {
    fn id(&self) -> &'static str {
        "memory_learn"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::LocalState
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Record a single-line categorized learning (<= 200 chars, max 220); use `skill_create` for playbooks.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string" },
                    "content": { "type": "string", "description": "1-line fact <= 200 chars (max 220)" },
                    "source": { "type": "string", "description":"Optional source of the fact, one line", "maxLength":120 },
                    "category": { "type": "string", "enum": ["GENERAL", "PREFERENCE", "LEARNING", "ERROR"] }
                },
                "required": ["key", "content"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(propose_memory(ctx, self, MemoryWriteTool::Learn, args))
    }
}

pub struct MemoryReinforceTool;
impl Tool for MemoryReinforceTool {
    fn id(&self) -> &'static str {
        "memory_reinforce"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::LocalState
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Increment hit_count on an existing memory key.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "key": { "type": "string" } },
                "required": ["key"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(change_existing_memory(ctx, self, args))
    }
}

pub struct MemoryForgetTool;
impl Tool for MemoryForgetTool {
    fn id(&self) -> &'static str {
        "memory_forget"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::LocalState
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Forget a stored memory by key.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "key": { "type": "string" } },
                "required": ["key"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(change_existing_memory(ctx, self, args))
    }
}

pub struct MemoryRecallTool;
impl Tool for MemoryRecallTool {
    fn id(&self) -> &'static str {
        "memory_recall"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Search active, evicted, and optional daily memories using BM25 ranked full-text search.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "include_daily": { "type": "boolean", "description": "Also search daily episodic logs (default false)" },
                    "limit": { "type": "integer", "description": "Max matches per bucket (default 15, max 50)" }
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
            let q = args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let include_daily = args
                .get("include_daily")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(15)
                .clamp(1, 50);
            let ranked = ctx
                .memory_store
                .search_ranked(q, true, true, include_daily, None, limit);
            let memories: Vec<_> = ranked.memories.into_iter().map(|h| h.entry).collect();
            let evicted_matches: Vec<_> = ranked
                .evicted_matches
                .into_iter()
                .map(|h| h.entry)
                .collect();
            let daily_matches: Vec<_> =
                ranked.daily_matches.into_iter().map(|h| h.entry).collect();
            let total = memories.len() + evicted_matches.len() + daily_matches.len();
            json!({
                "success": true,
                "memories": memories,
                "evicted_matches": evicted_matches,
                "daily_matches": daily_matches,
                "total": total,
            })
        })
    }
}

// --- Scheduling & Notes & Soul & Commitments ---

mod reminder;

// An imported reminder may still reference a legacy scheduled row. The task
// tools must never change that row on behalf of a notification-only request.
fn is_reminder_id(ctx: &ToolContext, id: &str) -> bool {
    ctx.commitment_store
        .list()
        .iter()
        .any(|c| c.id == id || c.linked_task_id.as_deref() == Some(id))
}

pub struct ScheduleTaskTool;
impl Tool for ScheduleTaskTool {
    fn id(&self) -> &'static str {
        "schedule_task"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Schedule or update an agent run (execute_at, cron, or on_heartbeat). Notification-only reminders are handled separately.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "string", "description": "Existing task id to update" },
                    "description": { "type": "string" },
                    "prompt": { "type": "string" },
                    "execute_at": { "type": "string", "description": "ISO 8601 datetime" },
                    "cron": { "type": "string", "description": "5-field cron expression" },
                    "on_heartbeat": { "type": "boolean" }
                },
                "required": ["description", "prompt"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if args.get("mode").is_some_and(|v| v != "agent_run")
                || args.get("commitment_id").is_some()
            {
                return json!({"success":false,"error":"Only agent runs are supported by schedule_task."});
            }
            let desc = args
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let prompt = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if desc.is_empty() || prompt.is_empty() {
                return json!({ "success": false, "error": "description and prompt are required" });
            }
            let cron_opt = args
                .get("cron")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(expr) = cron_opt
                && let Err(e) = CronExpression::parse(expr)
            {
                return json!({ "success": false, "error": format!("Invalid cron expression: {e}") });
            }
            let on_hb = args
                .get("on_heartbeat")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if on_hb
                && gestu_llm::pro::is_feature_locked_now(
                    gestu_llm::pro::ProFeature::HeartbeatCustomization,
                    &ctx.settings,
                )
            {
                return json!({
                    "success": false,
                    "locked": true,
                    "error": gestu_llm::pro::ProFeature::HeartbeatCustomization.locked_message(),
                });
            }
            let trigger = if on_hb {
                TaskTrigger::Heartbeat
            } else if cron_opt.is_some() {
                TaskTrigger::Cron
            } else {
                TaskTrigger::Time
            };
            let scheduled_at = args
                .get("execute_at")
                .and_then(|v| v.as_str())
                .and_then(|s| {
                    DateTime::parse_from_rfc3339(s)
                        .ok()
                        .map(|dt| dt.timestamp_millis())
                })
                .unwrap_or(0);

            if let Some(tid) = args
                .get("task_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if is_reminder_id(ctx, tid) {
                    return json!({"success":false,"error":"This is not an editable agent task."});
                }
                return match ctx.task_store.update_task(
                    tid,
                    Some(desc),
                    Some(prompt),
                    (scheduled_at > 0).then_some(scheduled_at),
                    Some(cron_opt),
                    Some(trigger),
                ) {
                    Some(t) => json!({ "success": true, "updated": true, "task": t }),
                    None => json!({ "success": false, "error": "Task id not found" }),
                };
            }

            if !on_hb
                && gestu_llm::pro::is_feature_locked_now(
                    gestu_llm::pro::ProFeature::SchedulingUnlimited,
                    &ctx.settings,
                )
            {
                let existing_tasks = ctx.task_store.list_tasks();
                let is_duplicate = existing_tasks.iter().any(|existing| {
                    existing.status == gestu_storage::models::TaskStatus::Pending
                        && existing.description.eq_ignore_ascii_case(desc)
                        && existing.trigger == trigger
                        && existing.cron.as_deref() == cron_opt
                });
                let pending_custom_count = existing_tasks
                    .iter()
                    .filter(|t| {
                        t.status == gestu_storage::models::TaskStatus::Pending
                            && matches!(t.trigger, TaskTrigger::Time | TaskTrigger::Cron)
                    })
                    .count();
                if !is_duplicate && pending_custom_count >= gestu_llm::pro::FREE_CUSTOM_TASK_LIMIT {
                    return json!({
                        "success": false,
                        "locked": true,
                        "error": format!(
                            "Free tier allows up to {} active scheduled tasks. {}",
                            gestu_llm::pro::FREE_CUSTOM_TASK_LIMIT,
                            gestu_llm::pro::ProFeature::SchedulingUnlimited.locked_message(),
                        ),
                    });
                }
            }

            match ctx.task_store.add_task_if_absent(
                desc,
                prompt,
                scheduled_at,
                cron_opt,
                trigger,
                |existing| {
                    existing.description.eq_ignore_ascii_case(desc)
                        && existing.trigger == trigger
                        && existing.cron.as_deref() == cron_opt
                },
            ) {
                AddTaskResult::Added(t) => json!({ "success": true, "task": t }),
                AddTaskResult::AlreadyPresent(t) => {
                    json!({ "success": true, "already_scheduled": true, "task": t })
                }
            }
        })
    }
}

pub struct ListTasksTool;
impl Tool for ListTasksTool {
    fn id(&self) -> &'static str {
        "list_tasks"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List scheduled tasks, or read one task's full prompt by task_id.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "task_id": { "type": "string" } }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let tasks = ctx.task_store.list_tasks();
            if let Some(tid) = args
                .get("task_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                return match tasks.into_iter().find(|t| t.id == tid) {
                    Some(t) => json!({ "success": true, "task": t }),
                    None => json!({ "success": false, "error": "Task not found" }),
                };
            }
            let summaries: Vec<Value> = tasks
                .into_iter()
                .map(|t| {
                    json!({
                        "id": t.id,
                        "description": t.description,
                        "trigger": t.trigger,
                        "cron": t.cron,
                        "scheduledAtEpochMs": t.scheduled_at_epoch_ms,
                        "status": t.status,
                    })
                })
                .collect();
            json!({ "success": true, "tasks": summaries })
        })
    }
}

pub struct CancelTaskTool;
impl Tool for CancelTaskTool {
    fn id(&self) -> &'static str {
        "cancel_task"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Cancel a scheduled task by id (requires confirmation).".into(),
            parameters: json!({
                "type": "object",
                "properties": { "task_id": { "type": "string" } },
                "required": ["task_id"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let tid = args
                .get("task_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if tid.is_empty() {
                return json!({ "success": false, "error": "task_id is required" });
            }
            if is_reminder_id(ctx, tid) || args.get("commitment_id").is_some() {
                return json!({"success":false,"error":"This is not a cancellable agent task."});
            }
            if let Some(gates) = &ctx.gates
                && !gates
                    .action
                    .confirm_action(
                        DestructiveActionType::TaskCancel,
                        "Cancel scheduled task",
                        tid,
                        vec![("Task ID".into(), tid.into())],
                        "",
                        ctx.conversation_id.clone(),
                    )
                    .await
            {
                return json!({ "success": false, "error": "User declined task cancellation." });
            }
            let removed = ctx.still_allowed(self)
                && !is_reminder_id(ctx, tid)
                && ctx.task_store.remove_task(tid);
            json!({ "success": removed })
        })
    }
}

pub struct UpdateNotesTool;
impl Tool for UpdateNotesTool {
    fn id(&self) -> &'static str {
        "update_notes"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::LocalState
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Update the pinned session scratchpad (rendered at end of system prompt)."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "notes": { "type": "string", "maxLength":4000 },
                    "content": { "type":"string", "maxLength":4000, "description":"Use instead of notes. An empty string clears the scratchpad." }
                },
                "oneOf":[{"required":["content"]},{"required":["notes"]}]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let notes = match (args.get("content"), args.get("notes")) {
                (Some(Value::String(text)), None) | (None, Some(Value::String(text)))
                    if text.chars().count() <= 4000 =>
                {
                    text
                }
                _ => {
                    return json!({"success":false,"error":"Provide exactly one of content or notes as a string up to 4000 characters. Pass an empty string to clear."});
                }
            };
            let mut guard = ctx.pinned_notes.lock().unwrap_or_else(|e| e.into_inner());
            *guard = notes.to_string();
            json!({ "success": true })
        })
    }
}

pub struct UpdateSoulTool;
impl Tool for UpdateSoulTool {
    fn id(&self) -> &'static str {
        "update_soul"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description:
                "Propose adding an enduring rule/trait to the user's Soul (requires approval)."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "addition": { "type": "string" },
                    "reason": { "type": "string" }
                },
                "required": ["addition", "reason"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let addition = args
                .get("addition")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let reason = args
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if addition.is_empty() {
                return json!({ "success": false, "error": "addition is required" });
            }
            let Some(gates) = &ctx.gates else {
                return memory_error("Soul approval is unavailable.");
            };
            let allowed = || {
                !ctx.unattended
                    && ctx.still_allowed(self)
                    && !gestu_llm::pro::is_feature_locked_now(
                        gestu_llm::pro::ProFeature::CustomSystemPrompt,
                        &ctx.settings,
                    )
            };
            use gestu_storage::settings::{DEFAULT_SOUL, KEY_SOUL};
            let old = ctx.settings.get_string(KEY_SOUL);
            if !allowed() || !gates.soul.request_promotion(addition, reason).await || !allowed() {
                return memory_error("Soul change was not approved.");
            }
            let mut soul = old.as_deref().unwrap_or(DEFAULT_SOUL).to_string();
            if !soul.ends_with('\n') {
                soul.push('\n');
            }
            soul.push_str(addition);
            if let Err(message) = ctx
                .memory_store
                .replace_soul_approved(old.as_deref(), &soul)
            {
                return memory_error(message);
            }
            json!({ "success": true })
        })
    }
}

async fn confirm_commitment(
    ctx: &ToolContext,
    tool: &dyn Tool,
    title: &str,
    text: &str,
    due_ms: i64,
    id: Option<&str>,
) -> bool {
    let Some(gates) = &ctx.gates else {
        return false;
    };
    if ctx.unattended || !ctx.still_allowed(tool) {
        return false;
    }
    let due = DateTime::<Utc>::from_timestamp_millis(due_ms)
        .map(|v| v.to_rfc3339())
        .unwrap_or_else(|| due_ms.to_string());
    let target = format!("{due} — {text}");
    let mut details = vec![("Due".into(), due)];
    if let Some(id) = id {
        details.push(("Reminder ID".into(), id.into()));
    }
    gates
        .action
        .confirm_action_mandatory(
            DestructiveActionType::CommitmentChange,
            title,
            target,
            details,
            "Reminders",
            ctx.conversation_id.clone(),
        )
        .await
        && ctx.still_allowed(tool)
}

pub struct CreateCommitmentTool;
impl Tool for CreateCommitmentTool {
    fn id(&self) -> &'static str {
        "create_commitment"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Request approval for one local notification per turn. Copy the user's complete explicit reminder request sentence verbatim into text, including its time. No promises, questions, conditions or recurring tasks."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "maxLength":280 },
                    "due_at": { "type": "string", "description": "Future RFC 3339 timestamp with timezone matching the quoted time (duration, day and clock, or ISO date)." }
                },
                "additionalProperties":false,
                "required": ["text", "due_at"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let (text, due_ms) = match reminder::verify(&args) {
                Ok(request) => request,
                Err(error) => return json!({"success":false,"error":error}),
            };
            if !confirm_commitment(ctx, self, "Create commitment", text, due_ms, None).await {
                return json!({"success":false,"error":"Commitment creation declined or disabled."});
            }
            if due_ms <= Utc::now().timestamp_millis() {
                return json!({"success":false,"error":"The due time passed before confirmation."});
            }
            if !crate::turn::claim_commitment() {
                return json!({"success":false,"error":"Only one reminder may be created per turn."});
            }
            let entry = ctx
                .commitment_store
                .add(text, due_ms, CommitmentBasis::UserRequest);
            json!({ "success": true,"commitment_id":entry.id,"status":entry.status, "commitment": entry })
        })
    }
}

pub struct ListCommitmentsTool;
impl Tool for ListCommitmentsTool {
    fn id(&self) -> &'static str {
        "list_commitments"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List tracked commitments, optionally filtered by status (default all)."
                .into(),
            parameters: json!({ "type": "object", "properties": {
                "status":{"type":"string","enum":["open","done","cancelled","expired","all"]}
            } }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if !ctx.still_allowed(self) {
                return json!({"success":false,"error":"Reminder listing is disabled."});
            }
            let filter = match args.get("status") {
                None => None,
                Some(v) => match v.as_str().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
                    Some("all") => None,
                    Some("open") => Some(CommitmentStatus::Open),
                    Some("done") => Some(CommitmentStatus::Done),
                    Some("cancelled") => Some(CommitmentStatus::Cancelled),
                    Some("expired") => Some(CommitmentStatus::Expired),
                    _ => {
                        return json!({"success":false,"error":"status must be open, done, cancelled, expired or all."});
                    }
                },
            };
            let mut entries = ctx.commitment_store.list();
            let open_count = entries
                .iter()
                .filter(|e| e.status == CommitmentStatus::Open)
                .count();
            if let Some(status) = filter {
                entries.retain(|e| e.status == status);
            }
            json!({"success":true,"count":entries.len(),"open_count":open_count,"commitments":entries})
        })
    }
}

pub struct CompleteCommitmentTool;
impl Tool for CompleteCommitmentTool {
    fn id(&self) -> &'static str {
        "complete_commitment"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Request approval to mark an open reminder done using its exact ID from list_commitments.".into(),
            parameters: json!({
                "type": "object",
                "additionalProperties":false,
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if !ctx.still_allowed(self) {
                return json!({"success":false,"error":"Reminder changes require interactive approval and enabled settings."});
            }
            let Some(id) = args
                .as_object()
                .filter(|o| o.len() == 1)
                .and_then(|o| o.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && *s == s.trim())
            else {
                return json!({"success":false,"error":"Supply only the exact open reminder ID."});
            };
            let Some(entry) = ctx
                .commitment_store
                .list()
                .into_iter()
                .find(|item| item.id == id && item.status == CommitmentStatus::Open)
            else {
                return json!({"success":false,"error":"No open commitment with that id."});
            };
            if !confirm_commitment(
                ctx,
                self,
                "Complete commitment",
                &entry.text,
                entry.due_at_epoch_ms,
                Some(id),
            )
            .await
            {
                return json!({"success":false,"error":"Commitment completion declined or disabled."});
            }
            if !ctx.commitment_store.mark_done_if_unchanged(&entry) {
                return json!({"success":false,"error":"Reminder changed or is no longer open."});
            }
            json!({ "success": true, "commitment_id":id,"status":CommitmentStatus::Done })
        })
    }
}

pub fn validate_open_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("url is required".to_string());
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("Invalid URL: {e}"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "Unsupported URL scheme '{other}' (only http and https are permitted)"
            ));
        }
    }
    if parsed.host_str().is_none_or(|h| h.trim().is_empty()) {
        return Err("URL must include a valid host".to_string());
    }
    Ok(parsed)
}

pub struct OpenUrlTool;
impl Tool for OpenUrlTool {
    fn id(&self) -> &'static str {
        "open_url"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Open a validated http/https URL in the user's default Windows browser."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "http or https URL to open" }
                },
                "required": ["url"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let raw = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let parsed = match validate_open_url(raw) {
                Ok(u) => u,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            if !ctx.unattended
                && let Some(gates) = &ctx.gates
                && !gates
                    .action
                    .confirm_action(
                        DestructiveActionType::Other,
                        "Open URL in browser",
                        parsed.as_str(),
                        vec![("URL".into(), parsed.as_str().to_string())],
                        parsed.as_str(),
                        ctx.conversation_id.clone(),
                    )
                    .await
            {
                return json!({ "success": false, "error": "User declined open_url." });
            }
            match open_url_in_shell(parsed.as_str()) {
                Ok(()) => json!({ "success": true, "url": parsed.as_str() }),
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

#[cfg(windows)]
fn open_url_in_shell(url: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::PCWSTR;

    let verb_w: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    let url_w: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    let res = unsafe {
        ShellExecuteW(
            None,
            PCWSTR::from_raw(verb_w.as_ptr()),
            PCWSTR::from_raw(url_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW returns an HINSTANCE > 32 on success.
    if (res.0 as isize) > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed with code {}", res.0 as isize))
    }
}

#[cfg(not(windows))]
fn open_url_in_shell(_url: &str) -> Result<(), String> {
    Err("open_url is only supported on Windows".to_string())
}

pub struct MemoryLogTool;
impl Tool for MemoryLogTool {
    fn id(&self) -> &'static str {
        "memory_log"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::LocalState
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Append a dated episodic note to the daily memory log (searchable via memory_search).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "content": { "type": "string", "description": "Concise episodic note (max 500 chars)" },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional topic tags"
                    }
                },
                "required": ["content"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if !ctx.settings.is_memory_writes_enabled() {
                return json!({ "success": false, "error": "Making new memories is currently toggled off." });
            }
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if content.is_empty() {
                return json!({ "success": false, "error": "content is required" });
            }
            let tags: Vec<String> = args
                .get("tags")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let details = format!("Append to daily log: {content}\nTags: {}", json!(tags));
            if !approve_memory_change(ctx, self, "Daily log", &details).await {
                return memory_error("Daily log change was not approved.");
            }
            let store = DailyMemoryLogStore::new(ctx.settings.clone());
            match store.append_approved(content, &tags) {
                Ok(entry) => json!({"success":true,"entry":entry}),
                Err(error) => memory_error(error),
            }
        })
    }
}

pub struct MemorySearchTool;
impl Tool for MemorySearchTool {
    fn id(&self) -> &'static str {
        "memory_search"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Search episodic daily memory logs by keyword, tags, or recent days."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search keywords (optional; blank returns recent)" },
                    "days": { "type": "integer", "description": "Optional lookback window in days (1..365)" },
                    "limit": { "type": "integer", "description": "Max entries to return (default 10, max 50)" }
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
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let days = args.get("days").and_then(|v| v.as_i64()).map(|d| d as i32);
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .map(|l| l as usize)
                .unwrap_or(10);
            let ranked = ctx
                .memory_store
                .search_ranked(query, false, false, true, days, limit);
            let entries: Vec<_> = ranked.daily_matches.into_iter().map(|h| h.entry).collect();
            json!({
                "success": true,
                "count": entries.len(),
                "entries": entries,
            })
        })
    }
}

pub struct PromoteLearningTool;
impl Tool for PromoteLearningTool {
    fn id(&self) -> &'static str {
        "promote_learning"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description:
                "Promote a durable memory/learning by key into the user's Soul (requires approval)."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string", "description": "Existing memory key to promote" },
                    "reason": { "type": "string", "description": "Why this learning should become permanent" }
                },
                "required": ["key"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if gestu_llm::pro::is_feature_locked_now(
                gestu_llm::pro::ProFeature::CustomSystemPrompt,
                &ctx.settings,
            ) {
                return json!({
                    "success": false,
                    "locked": true,
                    "error": gestu_llm::pro::ProFeature::CustomSystemPrompt.locked_message(),
                });
            }
            if !ctx.settings.is_memory_writes_enabled() {
                return json!({ "success": false, "error": "Making new memories is currently toggled off." });
            }
            let key = args
                .get("key")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if key.is_empty() {
                return json!({ "success": false, "error": "key is required" });
            }
            let Some(entry) = ctx
                .memory_store
                .get_all_memories()
                .into_iter()
                .find(|m| m.key == key)
            else {
                return json!({ "success": false, "error": format!("Memory key '{key}' not found") });
            };
            let reason = args
                .get("reason")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Repeatedly reinforced learning");
            let Some(gates) = &ctx.gates else {
                return memory_error("Promotion approval is unavailable.");
            };
            if ctx.unattended
                || !ctx.still_allowed(self)
                || !gates.soul.request_promotion(&entry.content, reason).await
                || !ctx.still_allowed(self)
                || gestu_llm::pro::is_feature_locked_now(
                    gestu_llm::pro::ProFeature::CustomSystemPrompt,
                    &ctx.settings,
                )
            {
                return memory_error("Learning promotion was not approved.");
            }
            if let Err(error) = ctx.memory_store.reinforce_approved(&entry, true) {
                return memory_error(error);
            }
            json!({
                "success": true,
                "promoted_key": key,
                "content": entry.content,
            })
        })
    }
}

pub struct ReadResultTool;
impl Tool for ReadResultTool {
    fn id(&self) -> &'static str {
        "read_result"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Read a truncated result in this chat. Use result_id or stdout_id/stderr_id as id. Repeat grep with next_offset to page matches.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "offset": { "type": "integer", "minimum":0, "description": "Start char offset (default 0)" },
                    "length": { "type": "integer", "minimum":1, "description": format!("Chars to read (default {DEFAULT_READ_RESULT_LENGTH}, capped at 12000)") },
                    "limit": { "type":"integer", "minimum":1, "description":"Alias of length, use only one" },
                    "grep": { "type": "string", "minLength":1, "maxLength":200, "description": "Case-insensitive line filter" }
                },
                "required": ["id"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            ToolResultStore::new(&ctx.data_dir, ctx.conversation_id.as_deref()).read(&args)
        })
    }
}

/// Escapes XML special characters (`&`, `<`, `>`, `"`, `'`) and removes disallowed XML 1.0 control
/// characters so interpolated strings are safe in both XML text nodes and PowerShell single-quoted
/// literals.
pub fn escape_toast_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c < '\x20' && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn build_notification_toast_script(title: &str, body: &str) -> String {
    let esc_title = escape_toast_xml(title);
    let esc_body = escape_toast_xml(body);
    format!(
        "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null; \
         [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null; \
         $xml = New-Object Windows.Data.Xml.Dom.XmlDocument; \
         $xml.LoadXml('<toast><visual><binding template=\"ToastGeneric\"><text>{esc_title}</text><text>{esc_body}</text></binding></visual></toast>'); \
         $toast = [Windows.UI.Notifications.ToastNotification]::new($xml); \
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('Gestu').Show($toast)"
    )
}

pub struct SendNotificationTool;
impl Tool for SendNotificationTool {
    fn id(&self) -> &'static str {
        "send_notification"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Display a native Windows toast notification to the user.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Notification title" },
                    "body": { "type": "string", "description": "Notification body text" }
                },
                "required": ["title", "body"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        _ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let body = args
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if title.is_empty() || body.is_empty() {
                return json!({ "success": false, "error": "title and body are required" });
            }
            let script = build_notification_toast_script(title, body);
            let encoded = crate::powershell::encode_powershell_utf16le(&script);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                use std::process::Stdio;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                std::thread::Builder::new()
                    .name("gestu-tool-toast".into())
                    .spawn(move || {
                        let _ = std::process::Command::new("powershell.exe")
                            .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .creation_flags(CREATE_NO_WINDOW)
                            .status();
                    })
                    .ok();
            }
            #[cfg(not(windows))]
            let _ = encoded;
            json!({
                "success": true,
                "title": title,
                "body": body,
            })
        })
    }
}

pub fn common_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(GetCurrentTimeTool),
        Arc::new(CalculateTool),
        Arc::new(WebFetchTool),
        Arc::new(WebSearchTool),
        Arc::new(OpenUrlTool),
        Arc::new(MemoryStoreTool),
        Arc::new(SubmitPlanTool),
        Arc::new(MemoryLearnTool),
        Arc::new(MemoryReinforceTool),
        Arc::new(MemoryForgetTool),
        Arc::new(MemoryRecallTool),
        Arc::new(MemoryLogTool),
        Arc::new(MemorySearchTool),
        Arc::new(PromoteLearningTool),
        Arc::new(ReadResultTool),
        Arc::new(SendNotificationTool),
        Arc::new(ScheduleTaskTool),
        Arc::new(ListTasksTool),
        Arc::new(CancelTaskTool),
        Arc::new(UpdateNotesTool),
        Arc::new(UpdateSoulTool),
        Arc::new(CreateCommitmentTool),
        Arc::new(ListCommitmentsTool),
        Arc::new(CompleteCommitmentTool),
    ]
}

#[cfg(test)]
mod eval_arith_tests {
    use super::eval_arith;

    #[test]
    fn supports_powers_functions_and_scientific_notation() {
        let compound = eval_arith("10000*(1+0.06)^20").unwrap();
        assert!((compound - 32071.354722128454).abs() < 1e-6);
        let compound_py = eval_arith("10000*(1+0.06)**20").unwrap();
        assert!((compound - compound_py).abs() < 1e-9);
        assert_eq!(eval_arith("2^3^2").unwrap(), 512.0);
        assert_eq!(eval_arith("-2^2").unwrap(), -4.0);
        assert_eq!(eval_arith("(-2)^2").unwrap(), 4.0);
        assert_eq!(eval_arith("2^-3").unwrap(), 0.125);
        assert_eq!(eval_arith("sqrt(144) + round(2.6)").unwrap(), 15.0);
        assert_eq!(eval_arith("Math.pow(3, 4) + min(5, 2, 9)").unwrap(), 83.0);
        assert_eq!(eval_arith("1.5e3 + 2e-1").unwrap(), 1500.2);
        assert!(eval_arith("1/0").is_err());
        assert!(eval_arith("evil()").is_err());
    }

    #[test]
    fn strip_html_tags_drops_scripts_styles_jsonld_and_comments() {
        let html = r#"<!doctype html>
        <html>
          <head>
            <title>Hidden Head</title>
            <script>function gtag(){dataLayer.push(arguments);}</script>
            <style>.nav { color: red; }</style>
          </head>
          <body>
            <!-- tracking comment -->
            <script type="application/ld+json">{"@context":"https://schema.org"}</script>
            <h1>AI News &amp; Models</h1>
            <p>First headline</p><p>Second headline&#39;s details</p>
            <svg><path d="M0 0"/></svg>
          </body>
        </html>"#;
        let text = super::strip_html_tags(html);
        assert!(!text.contains("gtag"), "script leaked: {text}");
        assert!(!text.contains("schema.org"), "json-ld leaked: {text}");
        assert!(!text.contains(".nav"), "style leaked: {text}");
        assert!(!text.contains("tracking comment"), "comment leaked: {text}");
        assert!(
            text.contains("AI News & Models"),
            "headline missing: {text}"
        );
        assert!(
            text.contains("First headline Second headline's details"),
            "paragraphs glued or unescaped: {text}"
        );
    }
}
