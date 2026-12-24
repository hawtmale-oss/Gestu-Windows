//! MCP OAuth 2.1 helpers implementing RFC 9728 (Protected Resource Metadata),
//! RFC 8414 (Authorization Server Metadata), RFC 7591 (Dynamic Client Registration),
//! PKCE `S256` (reusing `gestu_llm::subscription_auth`), RFC 8707 (`resource` indicator),
//! and DPAPI-encrypted token storage via `AppSettings`.

use chrono::Utc;
use gestu_llm::subscription_auth::{generate_pkce_pair, generate_random_token};
use gestu_storage::settings::AppSettings;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const OAUTH_TOKEN_KEY_PREFIX: &str = "mcp_oauth_token_";
const REFRESH_LEEWAY_MS: i64 = 120_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpOAuthToken {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_at_ms: Option<i64>,
    #[serde(default = "default_bearer")]
    pub token_type: String,
}

fn default_bearer() -> String {
    "Bearer".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthMetadata {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    #[serde(default)]
    pub registration_endpoint: Option<String>,
    #[serde(default)]
    pub scopes_supported: Vec<String>,
}

pub fn token_settings_key(server_id: &str) -> String {
    format!("{OAUTH_TOKEN_KEY_PREFIX}{server_id}")
}

pub fn load_oauth_token(settings: &AppSettings, server_id: &str) -> Option<McpOAuthToken> {
    let raw = settings.raw().get_string(&token_settings_key(server_id))?;
    serde_json::from_str(&raw).ok()
}

pub fn save_oauth_token(settings: &AppSettings, server_id: &str, token: &McpOAuthToken) {
    if let Ok(json_str) = serde_json::to_string(token) {
        settings
            .raw()
            .put_string(&token_settings_key(server_id), &json_str);
    }
}

pub fn clear_oauth_token(settings: &AppSettings, server_id: &str) {
    settings.raw().remove(&token_settings_key(server_id));
}

pub fn token_is_expired(token: &McpOAuthToken) -> bool {
    let Some(exp) = token.expires_at_ms else {
        return false;
    };
    Utc::now().timestamp_millis() + REFRESH_LEEWAY_MS >= exp
}

/// Parses `resource_metadata="..."` from an HTTP `WWW-Authenticate` challenge header (RFC 9728).
pub fn parse_www_authenticate_resource_metadata(header: &str) -> Option<String> {
    for part in header.split(',') {
        let p = part.trim();
        let lower = p.to_ascii_lowercase();
        let Some(idx) = lower.find("resource_metadata=") else {
            continue;
        };
        let rest = &p[idx + "resource_metadata=".len()..];
        let cleaned = rest.trim().trim_matches('"').trim_matches('\'');
        if !cleaned.is_empty() {
            return Some(cleaned.to_string());
        }
    }
    None
}

/// Discovers OAuth 2.1 Authorization Server metadata via RFC 9728 -> RFC 8414 well-known paths.
pub async fn discover_oauth_metadata(
    client: &Client,
    server_url: &str,
    resource_metadata_url: Option<&str>,
    total_privacy: bool,
) -> Result<OAuthMetadata, String> {
    if total_privacy {
        return Err("Blocked by Total Privacy Mode: MCP OAuth discovery disabled.".into());
    }
    let parsed_server = url::Url::parse(server_url).map_err(|e| format!("Invalid MCP URL: {e}"))?;
    let origin = parsed_server.origin().ascii_serialization();

    // 1. Try RFC 9728 Protected Resource Metadata to find the authorization server URL.
    let prm_url = resource_metadata_url
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("{origin}/.well-known/oauth-protected-resource"));
    let auth_server_origin = match client.get(&prm_url).send().await {
        Ok(resp) if resp.status().is_success() => resp
            .json::<Value>()
            .await
            .ok()
            .and_then(|v| {
                v.get("authorization_servers")
                    .and_then(|a| a.as_array())
                    .and_then(|arr| arr.first())
                    .and_then(|s| s.as_str())
                    .map(|s| s.trim_end_matches('/').to_string())
            })
            .unwrap_or_else(|| origin.clone()),
        _ => origin.clone(),
    };

    // 2. Fetch RFC 8414 Authorization Server Metadata.
    let meta_url = format!("{auth_server_origin}/.well-known/oauth-authorization-server");
    let resp = client
        .get(&meta_url)
        .send()
        .await
        .map_err(|e| format!("OAuth metadata fetch failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "OAuth metadata endpoint returned HTTP {}.",
            resp.status().as_u16()
        ));
    }
    resp.json::<OAuthMetadata>()
        .await
        .map_err(|e| format!("Invalid OAuth authorization server metadata: {e}"))
}

/// Performs RFC 7591 Dynamic Client Registration.
pub async fn register_dynamic_client(
    client: &Client,
    registration_endpoint: &str,
    redirect_uri: &str,
    total_privacy: bool,
) -> Result<String, String> {
    if total_privacy {
        return Err("Blocked by Total Privacy Mode: MCP OAuth DCR disabled.".into());
    }
    let body = json!({
        "client_name": "Gestu Desktop",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none"
    });
    let resp = client
        .post(registration_endpoint)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Dynamic client registration failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "OAuth DCR returned HTTP {}.",
            resp.status().as_u16()
        ));
    }
    let val: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid DCR response: {e}"))?;
    val.get("client_id")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
        .ok_or_else(|| "OAuth DCR response missing client_id".into())
}

pub struct McpPkceRequest {
    pub authorize_url: String,
    pub state: String,
    pub verifier: String,
    pub redirect_uri: String,
}

/// Builds an OAuth 2.1 Authorization Code + PKCE `S256` URL with RFC 8707 `resource` indicator.
pub fn build_authorize_url(
    authorization_endpoint: &str,
    client_id: &str,
    redirect_uri: &str,
    resource_url: &str,
    scopes: &[String],
) -> Result<McpPkceRequest, String> {
    let (verifier, challenge) = generate_pkce_pair();
    let state = generate_random_token(24);
    let mut url =
        url::Url::parse(authorization_endpoint).map_err(|e| format!("Invalid auth URL: {e}"))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code");
        q.append_pair("client_id", client_id);
        q.append_pair("redirect_uri", redirect_uri);
        q.append_pair("state", &state);
        q.append_pair("code_challenge", &challenge);
        q.append_pair("code_challenge_method", "S256");
        if !resource_url.trim().is_empty() {
            q.append_pair("resource", resource_url.trim());
        }
        if !scopes.is_empty() {
            q.append_pair("scope", &scopes.join(" "));
        }
    }
    Ok(McpPkceRequest {
        authorize_url: url.to_string(),
        state,
        verifier,
        redirect_uri: redirect_uri.to_string(),
    })
}

/// Exchanges an authorization code for tokens.
pub async fn exchange_code(
    client: &Client,
    token_endpoint: &str,
    client_id: &str,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
    resource_url: &str,
    total_privacy: bool,
) -> Result<McpOAuthToken, String> {
    if total_privacy {
        return Err("Blocked by Total Privacy Mode: MCP OAuth token exchange disabled.".into());
    }
    let mut params = vec![
        ("grant_type", "authorization_code".to_string()),
        ("client_id", client_id.to_string()),
        ("code", code.to_string()),
        ("code_verifier", verifier.to_string()),
        ("redirect_uri", redirect_uri.to_string()),
    ];
    if !resource_url.trim().is_empty() {
        params.push(("resource", resource_url.trim().to_string()));
    }
    post_token_form(client, token_endpoint, &params, None).await
}

/// Refreshes an expired MCP OAuth 2.1 token using `refresh_token`.
pub async fn refresh_token(
    client: &Client,
    token_endpoint: &str,
    client_id: Option<&str>,
    current_refresh_token: &str,
    total_privacy: bool,
) -> Result<McpOAuthToken, String> {
    if total_privacy {
        return Err("Blocked by Total Privacy Mode: MCP OAuth refresh disabled.".into());
    }
    let mut params = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", current_refresh_token.to_string()),
    ];
    if let Some(cid) = client_id.filter(|s| !s.trim().is_empty()) {
        params.push(("client_id", cid.to_string()));
    }
    post_token_form(client, token_endpoint, &params, Some(current_refresh_token)).await
}

async fn post_token_form(
    client: &Client,
    token_endpoint: &str,
    params: &[(&str, String)],
    fallback_refresh: Option<&str>,
) -> Result<McpOAuthToken, String> {
    let encoded_body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params.iter().map(|(k, v)| (*k, v.as_str())))
        .finish();
    let resp = client
        .post(token_endpoint)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(encoded_body)
        .send()
        .await
        .map_err(|e| format!("OAuth token request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "OAuth token endpoint returned HTTP {}.",
            resp.status().as_u16()
        ));
    }
    let val: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid OAuth token JSON: {e}"))?;
    let access_token = val
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
        .ok_or_else(|| "OAuth token response missing access_token".to_string())?;
    let refresh_token = val
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
        .or_else(|| fallback_refresh.map(ToString::to_string));
    let expires_at_ms = val
        .get("expires_in")
        .and_then(|v| v.as_i64())
        .map(|s| Utc::now().timestamp_millis() + s.saturating_mul(1000));
    let token_type = val
        .get("token_type")
        .and_then(|v| v.as_str())
        .unwrap_or("Bearer")
        .to_string();
    Ok(McpOAuthToken {
        access_token,
        refresh_token,
        expires_at_ms,
        token_type,
    })
}

/// Awaits one RFC 8252 loopback HTTP callback on `listener` and returns the authorization `code`
/// after constant-time `state` verification.
pub async fn await_loopback_callback(
    listener: TcpListener,
    expected_state: &str,
    timeout: std::time::Duration,
) -> Result<String, String> {
    let (mut stream, _) = tokio::time::timeout(timeout, listener.accept())
        .await
        .map_err(|_| "Timed out waiting for OAuth browser callback.".to_string())?
        .map_err(|e| format!("Loopback callback accept failed: {e}"))?;
    let mut buf = vec![0u8; 8192];
    let n = stream
        .read(&mut buf)
        .await
        .map_err(|e| format!("Failed reading OAuth callback: {e}"))?;
    let req_text = String::from_utf8_lossy(&buf[..n]);
    let first_line = req_text.lines().next().unwrap_or("");
    let path_q = first_line.split_whitespace().nth(1).unwrap_or("/");
    let parsed = url::Url::parse(&format!("http://127.0.0.1{path_q}"))
        .map_err(|e| format!("Malformed callback URL: {e}"))?;
    let mut code = None;
    let mut state = None;
    let mut err = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            "error" => err = Some(v.into_owned()),
            _ => {}
        }
    }
    let state_ok = state
        .as_deref()
        .is_some_and(|s| constant_time_eq_bytes(s.as_bytes(), expected_state.as_bytes()));
    let (status_line, body) = if err.is_some() || !state_ok || code.is_none() {
        (
            "HTTP/1.1 400 Bad Request",
            "<html><body><h3>MCP sign-in failed. You may close this window.</h3></body></html>",
        )
    } else {
        (
            "HTTP/1.1 200 OK",
            "<html><body><h3>MCP server connected. You may close this window.</h3></body></html>",
        )
    };
    let resp = format!(
        "{status_line}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    if let Some(e) = err {
        return Err(format!("OAuth error: {e}"));
    }
    if !state_ok {
        return Err("OAuth state mismatch (possible CSRF).".into());
    }
    code.ok_or_else(|| "OAuth callback missing code parameter.".into())
}

fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_www_authenticate_resource_metadata() {
        let hdr = r#"Bearer realm="mcp", resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource""#;
        assert_eq!(
            parse_www_authenticate_resource_metadata(hdr).as_deref(),
            Some("https://mcp.example.com/.well-known/oauth-protected-resource")
        );
    }

    #[test]
    fn builds_pkce_s256_authorize_url_with_resource_indicator() {
        let req = build_authorize_url(
            "https://auth.example.com/authorize",
            "client-123",
            "http://127.0.0.1:43210/cb",
            "https://mcp.example.com/mcp",
            &["read".into(), "write".into()],
        )
        .unwrap();
        assert!(req.authorize_url.contains("code_challenge_method=S256"));
        assert!(req.authorize_url.contains("resource=https%3A%2F%2Fmcp.example.com%2Fmcp"));
        assert!(req.authorize_url.contains("client_id=client-123"));
        assert!(!req.verifier.is_empty());
        assert!(!req.state.is_empty());
    }
}
