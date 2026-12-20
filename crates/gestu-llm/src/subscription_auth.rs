//! Experimental subscription sign-in connectors (Settings -> Developer & Diagnostics).
//!
//! Supports two strictly Terms-of-Service-compliant ways to use existing AI subscriptions
//! without manually pasting static pay-as-you-go API keys:
//! 1. **OpenAI "Sign in with ChatGPT" (SIWC)** — official RFC 8252 OAuth 2.0 + PKCE (`S256`)
//!    loopback flow (`dynamic_agent_client` -> dynamically registered `oaiapp_*` client ID,
//!    short-lived Bearer access token + rotating refresh token stored under Windows DPAPI).
//! 2. **Official Unmodified CLI Bridges** — one-click presets & status probes for Anthropic
//!    **Claude Code** (`claude`), OpenAI **Codex CLI** (`codex`), and Google **Gemini CLI**
//!    (`gemini`). Gestu spawns the user's unmodified official CLI binary directly and NEVER
//!    reads, extracts, or proxies another CLI's OAuth credentials.

use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use rand::Rng as _;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use gestu_storage::models::ServiceInstance;
use gestu_storage::settings::AppSettings;

pub const KEY_EXP_SUB_AUTH_ENABLED: &str = "exp_subscription_auth_enabled_v1";
pub const KEY_OPENAI_SIWC_SESSION: &str = "exp_openai_siwc_session_v1";
pub const KEY_OPENAI_SIWC_HOST_ID: &str = "exp_openai_siwc_host_id_v1";

pub const OPENAI_SIWC_INSTANCE_ID: &str = "exp-sub-openai-chatgpt";
pub const CLAUDE_CODE_INSTANCE_ID: &str = "exp-sub-claude-code";
pub const CODEX_CLI_INSTANCE_ID: &str = "exp-sub-codex-cli";
pub const GEMINI_CLI_INSTANCE_ID: &str = "exp-sub-gemini-cli";

pub const OPENAI_SIWC_AUTHORIZE_URL: &str = "https://auth.openai.com/api/accounts/authorize";
pub const OPENAI_SIWC_TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
pub const OPENAI_SIWC_RESOURCE: &str = "https://api.openai.com/v1";
pub const OPENAI_SIWC_SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
pub const OPENAI_SIWC_DYNAMIC_CLIENT_ID: &str = "dynamic_agent_client";
pub const OPENAI_SIWC_DEFAULT_MODEL: &str = "gpt-5.4";

/// Refresh access tokens automatically when fewer than 120 seconds remain.
const REFRESH_LEEWAY_MS: i64 = 120_000;

/// Stored DPAPI-encrypted OpenAI "Sign in with ChatGPT" session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenAiSiwcSession {
    /// Dynamically issued per-user/workspace client ID (e.g. `oaiapp_...`), never the literal
    /// registration placeholder `dynamic_agent_client`.
    pub client_id: String,
    /// Stable host identifier sent as `ext_agent_host_id`.
    pub host_id: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Epoch milliseconds when `access_token` expires.
    pub expires_at_ms: i64,
    #[serde(default)]
    pub account_email: Option<String>,
    #[serde(default)]
    pub account_label: Option<String>,
    #[serde(default)]
    pub plan_type: Option<String>,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl OpenAiSiwcSession {
    pub fn is_expired_or_near_expiry(&self, now_ms: i64) -> bool {
        self.expires_at_ms <= now_ms.saturating_add(REFRESH_LEEWAY_MS)
    }

    pub fn display_identity(&self) -> String {
        if let Some(email) = self
            .account_email
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            email.trim().to_string()
        } else if let Some(label) = self
            .account_label
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            label.trim().to_string()
        } else {
            "ChatGPT account".to_string()
        }
    }
}

/// Returns whether Experimental Subscription Sign-Ins are enabled in Settings -> Developer.
pub fn experimental_subscription_auth_enabled(settings: &AppSettings) -> bool {
    settings
        .raw()
        .get_bool(KEY_EXP_SUB_AUTH_ENABLED)
        .unwrap_or(false)
}

pub fn set_experimental_subscription_auth_enabled(settings: &AppSettings, enabled: bool) {
    settings.raw().put_bool(KEY_EXP_SUB_AUTH_ENABLED, enabled);
}

/// Stable per-PC UUIDv4 used as OpenAI `ext_agent_host_id`.
pub fn openai_siwc_host_id(settings: &AppSettings) -> String {
    if let Some(existing) = settings
        .get_string(KEY_OPENAI_SIWC_HOST_ID)
        .filter(|s| !s.trim().is_empty())
    {
        return existing;
    }
    let id = Uuid::new_v4().to_string();
    settings.put_string(KEY_OPENAI_SIWC_HOST_ID, &id);
    id
}

pub fn load_openai_siwc_session(settings: &AppSettings) -> Option<OpenAiSiwcSession> {
    let raw = settings.get_string(KEY_OPENAI_SIWC_SESSION)?;
    if raw.trim().is_empty() {
        return None;
    }
    serde_json::from_str::<OpenAiSiwcSession>(&raw).ok()
}

pub fn save_openai_siwc_session(settings: &AppSettings, session: &OpenAiSiwcSession) {
    if let Ok(json) = serde_json::to_string(session) {
        settings.put_string(KEY_OPENAI_SIWC_SESSION, &json);
    }
}

pub fn sign_out_openai_siwc(settings: &AppSettings) {
    settings.remove(KEY_OPENAI_SIWC_SESSION);
    remove_subscription_instance(settings, OPENAI_SIWC_INSTANCE_ID);
}

/// Generates a cryptographically random URL-safe unpadded token (`byte_len` random bytes).
pub fn generate_random_token(byte_len: usize) -> String {
    let mut buf = vec![0u8; byte_len.max(16)];
    rand::rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

/// Generates an RFC 7636 PKCE `(code_verifier, code_challenge)` pair using `S256`.
pub fn generate_pkce_pair() -> (String, String) {
    let verifier = generate_random_token(48);
    let challenge = pkce_s256_challenge(&verifier);
    (verifier, challenge)
}

/// Computes the RFC 7636 `S256` challenge (`BASE64URL(SHA256(ASCII(verifier)))`).
pub fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

/// Builds the official OpenAI "Sign in with ChatGPT" authorization URL for loopback PKCE.
pub fn build_openai_siwc_authorize_url(
    settings: &AppSettings,
    redirect_uri: &str,
    code_challenge: &str,
    state: &str,
    nonce: &str,
) -> String {
    let host_id = openai_siwc_host_id(settings);
    let client_id = load_openai_siwc_session(settings)
        .map(|s| s.client_id)
        .filter(|id| !id.trim().is_empty() && id != OPENAI_SIWC_DYNAMIC_CLIENT_ID)
        .unwrap_or_else(|| OPENAI_SIWC_DYNAMIC_CLIENT_ID.to_string());

    let mut url =
        url::Url::parse(OPENAI_SIWC_AUTHORIZE_URL).expect("valid OpenAI SIWC authorize URL");
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("scope", OPENAI_SIWC_SCOPES)
        .append_pair("resource", OPENAI_SIWC_RESOURCE)
        .append_pair("code_challenge", code_challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", state)
        .append_pair("nonce", nonce)
        .append_pair("agent_name_hint", "Gestu Desktop")
        .append_pair("ext_agent_host_id", &host_id);
    url.to_string()
}

/// Decodes the unverified payload segment of a JWT solely for non-security UI display fields
/// (account email / display name / plan label). Never used for authorization decisions.
pub fn extract_jwt_display_claims(jwt: &str) -> Option<serde_json::Value> {
    let payload_b64 = jwt.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    serde_json::from_slice::<serde_json::Value>(&bytes).ok()
}

/// Exchanges an OpenAI SIWC authorization code for tokens at `token_url` (defaults to
/// [`OPENAI_SIWC_TOKEN_URL`]).
pub async fn exchange_openai_siwc_code(
    client: &Client,
    token_url: &str,
    code: &str,
    callback_client_id: Option<&str>,
    redirect_uri: &str,
    code_verifier: &str,
    host_id: &str,
) -> Result<OpenAiSiwcSession, String> {
    let effective_client_id = callback_client_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(OPENAI_SIWC_DYNAMIC_CLIENT_ID);

    let form = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("client_id", effective_client_id),
        ("redirect_uri", redirect_uri),
        ("code_verifier", code_verifier),
        ("resource", OPENAI_SIWC_RESOURCE),
    ];

    let encoded = encode_form_urlencoded(&form);
    let resp = client
        .post(token_url)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(encoded)
        .send()
        .await
        .map_err(|e| format!("OpenAI OAuth token exchange network error: {e}"))?;
    let status = resp.status().as_u16();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("Failed reading OpenAI OAuth token response: {e}"))?;
    if !(200..300).contains(&status) {
        return Err(
            friendly_openai_siwc_error(status, &body).unwrap_or_else(|| {
                format!(
                    "OpenAI sign-in failed (HTTP {status}): {}",
                    truncate_err(&body)
                )
            }),
        );
    }

    parse_openai_token_response(&body, callback_client_id, host_id, None)
}

/// Refreshes a stored OpenAI SIWC session using its rotating `refresh_token`.
pub async fn refresh_openai_siwc_token(
    client: &Client,
    token_url: &str,
    existing: &OpenAiSiwcSession,
) -> Result<OpenAiSiwcSession, String> {
    if existing.refresh_token.trim().is_empty() {
        return Err("No refresh token stored — please sign in with ChatGPT again.".into());
    }
    let form = [
        ("grant_type", "refresh_token"),
        ("refresh_token", existing.refresh_token.as_str()),
        ("client_id", existing.client_id.as_str()),
        ("resource", OPENAI_SIWC_RESOURCE),
    ];

    let encoded = encode_form_urlencoded(&form);
    let resp = client
        .post(token_url)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(encoded)
        .send()
        .await
        .map_err(|e| format!("OpenAI token refresh network error: {e}"))?;
    let status = resp.status().as_u16();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("Failed reading OpenAI refresh response: {e}"))?;
    if !(200..300).contains(&status) {
        return Err(
            friendly_openai_siwc_error(status, &body).unwrap_or_else(|| {
                format!(
                    "OpenAI token refresh failed (HTTP {status}): {}",
                    truncate_err(&body)
                )
            }),
        );
    }

    parse_openai_token_response(
        &body,
        Some(&existing.client_id),
        &existing.host_id,
        Some(existing),
    )
}

fn encode_form_urlencoded(pairs: &[(&str, &str)]) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        ser.append_pair(k, v);
    }
    ser.finish()
}

fn parse_openai_token_response(
    body: &str,
    fallback_client_id: Option<&str>,
    host_id: &str,
    prior: Option<&OpenAiSiwcSession>,
) -> Result<OpenAiSiwcSession, String> {
    let val: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| format!("Invalid JSON from OpenAI token endpoint: {e}"))?;
    let access_token = val
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "OpenAI token response did not include an access_token.".to_string())?
        .to_string();
    let refresh_token = val
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| prior.map(|p| p.refresh_token.clone()))
        .unwrap_or_default();
    let expires_in = val
        .get("expires_in")
        .and_then(|v| v.as_i64())
        .unwrap_or(3600)
        .clamp(60, 86_400 * 30);
    let now_ms = Utc::now().timestamp_millis();
    let expires_at_ms = now_ms.saturating_add(expires_in * 1000);

    let client_id = val
        .get("client_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != OPENAI_SIWC_DYNAMIC_CLIENT_ID)
        .or_else(|| {
            fallback_client_id
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != OPENAI_SIWC_DYNAMIC_CLIENT_ID)
        })
        .or_else(|| prior.map(|p| p.client_id.as_str()))
        .ok_or_else(|| {
            "OpenAI did not return a persistent dynamic client_id (refusing to persist dynamic_agent_client)."
                .to_string()
        })?
        .to_string();

    let scope = val
        .get("scope")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| prior.map(|p| p.scope.clone()))
        .unwrap_or_else(|| OPENAI_SIWC_SCOPES.to_string());

    let claims = val
        .get("id_token")
        .and_then(|v| v.as_str())
        .and_then(extract_jwt_display_claims);
    let account_email = claims
        .as_ref()
        .and_then(|c| c.get("email").and_then(|v| v.as_str()))
        .map(str::to_string)
        .or_else(|| prior.and_then(|p| p.account_email.clone()));
    let account_label = claims
        .as_ref()
        .and_then(|c| {
            c.get("name")
                .or_else(|| c.get("preferred_username"))
                .and_then(|v| v.as_str())
        })
        .map(str::to_string)
        .or_else(|| prior.and_then(|p| p.account_label.clone()));
    let plan_type = claims
        .as_ref()
        .and_then(|c| {
            c.get("https://api.openai.com/auth")
                .and_then(|a| a.get("chatgpt_plan_type"))
                .and_then(|v| v.as_str())
        })
        .map(str::to_string)
        .or_else(|| prior.and_then(|p| p.plan_type.clone()));

    Ok(OpenAiSiwcSession {
        client_id,
        host_id: host_id.to_string(),
        access_token,
        refresh_token,
        expires_at_ms,
        account_email,
        account_label,
        plan_type,
        scope,
        updated_at_ms: now_ms,
    })
}

/// Returns a valid OpenAI SIWC Bearer token, transparently refreshing if near expiry.
/// Fails closed (returns `Ok(None)`) when Experimental Subscription Sign-Ins are off or
/// Total Privacy Mode is enabled.
pub async fn ensure_fresh_openai_siwc_token(
    client: &Client,
    settings: &AppSettings,
) -> Result<Option<String>, String> {
    if !experimental_subscription_auth_enabled(settings) || settings.total_privacy_mode() {
        return Ok(None);
    }
    let Some(session) = load_openai_siwc_session(settings) else {
        return Ok(None);
    };
    let now_ms = Utc::now().timestamp_millis();
    if !session.is_expired_or_near_expiry(now_ms) {
        return Ok(Some(session.access_token));
    }
    let refreshed = refresh_openai_siwc_token(client, OPENAI_SIWC_TOKEN_URL, &session).await?;
    save_openai_siwc_session(settings, &refreshed);
    Ok(Some(refreshed.access_token))
}

/// Maps OpenAI's Sign in with ChatGPT specific error codes into clear user-facing guidance.
pub fn friendly_openai_siwc_error(status: u16, body: &str) -> Option<String> {
    let low = body.to_ascii_lowercase();
    if low.contains("subscription_sharing_user_not_eligible") {
        return Some(
            "Your OpenAI account is not currently eligible for ChatGPT subscription sharing (requires an eligible Plus, Pro, or Team plan with subscription sharing enabled)."
                .into(),
        );
    }
    if low.contains("subscription_sharing_usage_limit_exceeded") {
        return Some(
            "You hit your ChatGPT subscription sharing usage cap for this period. Wait for your quota window to reset or adjust sharing limits in ChatGPT settings."
                .into(),
        );
    }
    if status == 401 && low.contains("invalid_grant") {
        return Some(
            "Your ChatGPT sign-in session expired or was revoked. Click 'Sign in with ChatGPT' in Settings -> Developer & Diagnostics to reconnect."
                .into(),
        );
    }
    None
}

fn truncate_err(body: &str) -> String {
    let clean = body.trim().replace('\n', " ");
    if clean.chars().count() <= 240 {
        clean
    } else {
        let mut s: String = clean.chars().take(240).collect();
        s.push('…');
        s
    }
}

// --- Official Subscription CLI Presets (Claude Code, Codex CLI, Gemini CLI) ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubscriptionCliPreset {
    pub id: &'static str,
    pub display_name: &'static str,
    pub subscription_label: &'static str,
    pub binary: &'static str,
    pub command_template: &'static str,
    pub login_command: &'static str,
    pub install_hint: &'static str,
    pub instance_id: &'static str,
    pub default_model: &'static str,
}

pub const SUBSCRIPTION_CLI_PRESETS: &[SubscriptionCliPreset] = &[
    SubscriptionCliPreset {
        id: "claude-code",
        display_name: "Claude Code",
        subscription_label: "Anthropic Claude Pro / Max",
        binary: "claude",
        command_template: "claude -p --output-format text",
        login_command: "claude login",
        install_hint: "npm install -g @anthropic-ai/claude-code",
        instance_id: CLAUDE_CODE_INSTANCE_ID,
        default_model: "claude-code-sub",
    },
    SubscriptionCliPreset {
        id: "codex-cli",
        display_name: "Codex CLI",
        subscription_label: "OpenAI ChatGPT Plus / Pro / Team",
        binary: "codex",
        command_template: "codex exec -",
        login_command: "codex login",
        install_hint: "npm install -g @openai/codex",
        instance_id: CODEX_CLI_INSTANCE_ID,
        default_model: "codex-cli-sub",
    },
    SubscriptionCliPreset {
        id: "gemini-cli",
        display_name: "Gemini CLI",
        subscription_label: "Google Account / Google One AI Pro",
        binary: "gemini",
        command_template: "gemini -p \"\"",
        login_command: "gemini",
        install_hint: "npm install -g @google/gemini-cli",
        instance_id: GEMINI_CLI_INSTANCE_ID,
        default_model: "gemini-cli-sub",
    },
];

pub fn subscription_cli_preset(id: &str) -> Option<&'static SubscriptionCliPreset> {
    SUBSCRIPTION_CLI_PRESETS.iter().find(|p| p.id == id)
}

/// Friendly display name for experimental subscription service instances shown in the model picker.
pub fn subscription_instance_display_name(instance_id: &str) -> Option<&'static str> {
    match instance_id {
        OPENAI_SIWC_INSTANCE_ID => Some("ChatGPT Subscription (Experimental)"),
        CLAUDE_CODE_INSTANCE_ID => Some("Claude Code (Subscription)"),
        CODEX_CLI_INSTANCE_ID => Some("Codex CLI (Subscription)"),
        GEMINI_CLI_INSTANCE_ID => Some("Gemini CLI (Subscription)"),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscriptionCliStatus {
    pub preset: SubscriptionCliPreset,
    pub installed_path: Option<PathBuf>,
    /// Non-invasive existence check for the official CLI's own local auth marker file.
    /// Gestu NEVER reads or parses the contents of another CLI's credentials.
    pub auth_marker_present: bool,
}

/// Resolves a CLI binary on `PATH` and common Windows global-npm / user bin directories,
/// preferring `.exe`, `.cmd`, `.bat`, then bare filename.
pub fn resolve_cli_binary(binary: &str) -> Option<PathBuf> {
    let trimmed = binary.trim();
    if trimmed.is_empty() {
        return None;
    }
    let direct = PathBuf::from(trimmed);
    if direct.is_file() {
        return Some(direct);
    }

    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(path_os) = std::env::var_os("PATH") {
        search_dirs.extend(std::env::split_paths(&path_os));
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            search_dirs.push(PathBuf::from(appdata).join("npm"));
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let p = PathBuf::from(profile);
            search_dirs.push(p.join(".local").join("bin"));
            search_dirs.push(p.join(".claude").join("local"));
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            search_dirs.push(PathBuf::from(local).join("Programs"));
        }
    }

    #[cfg(windows)]
    let exts = [".exe", ".cmd", ".bat", ""];
    #[cfg(not(windows))]
    let exts = [""];

    let has_ext = PathBuf::from(trimmed).extension().is_some();
    for dir in search_dirs {
        if has_ext {
            let cand = dir.join(trimmed);
            if cand.is_file() {
                return Some(cand);
            }
        } else {
            for ext in exts {
                let cand = dir.join(format!("{trimmed}{ext}"));
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    None
}

fn cli_auth_marker_present(preset_id: &str) -> bool {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()
        .map(PathBuf::from);
    let Some(home) = home else {
        return false;
    };
    match preset_id {
        "claude-code" => {
            home.join(".claude").join(".credentials.json").is_file()
                || home.join(".claude.json").is_file()
        }
        "codex-cli" => home.join(".codex").join("auth.json").is_file(),
        "gemini-cli" => {
            home.join(".gemini").join("oauth_creds.json").is_file()
                || home.join(".gemini").join("google_accounts.json").is_file()
        }
        _ => false,
    }
}

/// Probes all official subscription CLIs locally (fast filesystem checks only, zero network calls).
pub fn probe_subscription_clis() -> Vec<SubscriptionCliStatus> {
    SUBSCRIPTION_CLI_PRESETS
        .iter()
        .map(|preset| SubscriptionCliStatus {
            preset: *preset,
            installed_path: resolve_cli_binary(preset.binary),
            auth_marker_present: cli_auth_marker_present(preset.id),
        })
        .collect()
}

/// Adds or updates a configured service instance for an experimental subscription connector and
/// optionally promotes it as the active model.
pub fn ensure_subscription_instance_configured(
    settings: &AppSettings,
    instance_id: &str,
    service_id: &str,
    model_id: &str,
    base_url: Option<&str>,
    make_active: bool,
) {
    let mut instances = settings.configured_service_instances();
    if !instances.iter().any(|i| i.instance_id == instance_id) {
        instances.push(ServiceInstance {
            instance_id: instance_id.to_string(),
            service_id: service_id.to_string(),
        });
        settings.set_configured_service_instances(&instances);
    }
    if !model_id.trim().is_empty() && settings.instance_model_id(instance_id).trim().is_empty() {
        settings.set_instance_model_id(instance_id, model_id);
    }
    if let Some(url) = base_url {
        settings.set_instance_base_url(instance_id, url);
    }
    settings.set_service_instance_enabled(instance_id, true);
    if make_active {
        settings.set_current_service_id(instance_id);
    }
}

/// Removes an experimental subscription service instance from configured services.
pub fn remove_subscription_instance(settings: &AppSettings, instance_id: &str) {
    let mut instances = settings.configured_service_instances();
    let before = instances.len();
    instances.retain(|i| i.instance_id != instance_id);
    if instances.len() != before {
        settings.set_configured_service_instances(&instances);
    }
    if settings.current_service_id() == instance_id {
        if let Some(first) = instances.first() {
            settings.set_current_service_id(&first.instance_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn make_settings() -> AppSettings {
        AppSettings::new(Arc::new(InMemorySettings::new()))
    }

    #[test]
    fn pkce_s256_matches_rfc7636_vector() {
        // RFC 7636 Appendix B test vector
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(pkce_s256_challenge(verifier), expected);

        let (v, c) = generate_pkce_pair();
        assert!(v.len() >= 43);
        assert_eq!(pkce_s256_challenge(&v), c);
    }

    #[test]
    fn openai_siwc_authorize_url_uses_dynamic_client_then_persisted_client() {
        let settings = make_settings();
        let u1 = build_openai_siwc_authorize_url(
            &settings,
            "http://127.0.0.1:43210/auth/openai/callback",
            "chal123",
            "state456",
            "nonce789",
        );
        assert!(u1.starts_with(OPENAI_SIWC_AUTHORIZE_URL));
        assert!(u1.contains("client_id=dynamic_agent_client"));
        assert!(u1.contains("chatgpt.tokens.use.direct"));
        assert!(u1.contains("code_challenge_method=S256"));
        assert!(u1.contains("ext_agent_host_id="));

        // Once a real oaiapp_* client_id is stored, subsequent sign-ins reuse it.
        save_openai_siwc_session(
            &settings,
            &OpenAiSiwcSession {
                client_id: "oaiapp_test123".into(),
                host_id: openai_siwc_host_id(&settings),
                access_token: "tok".into(),
                refresh_token: "ref".into(),
                expires_at_ms: Utc::now().timestamp_millis() + 3_600_000,
                account_email: Some("dev@example.com".into()),
                account_label: None,
                plan_type: Some("plus".into()),
                scope: OPENAI_SIWC_SCOPES.into(),
                updated_at_ms: Utc::now().timestamp_millis(),
            },
        );
        let u2 = build_openai_siwc_authorize_url(
            &settings,
            "http://127.0.0.1:43210/auth/openai/callback",
            "chal123",
            "state456",
            "nonce789",
        );
        assert!(u2.contains("client_id=oaiapp_test123"));
        assert!(!u2.contains("dynamic_agent_client"));
    }

    #[tokio::test]
    async fn openai_siwc_exchange_and_refresh_round_trip_and_privacy_gate() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let id_payload = URL_SAFE_NO_PAD
            .encode(r#"{"email":"alice@example.com","name":"Alice","https://api.openai.com/auth":{"chatgpt_plan_type":"pro"}}"#);
        let fake_jwt = format!("eyJhbGciOiJub25lIn0.{id_payload}.sig");
        let fake_jwt_clone = fake_jwt.clone();

        tokio::spawn(async move {
            for idx in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let resp_json = if idx == 0 {
                    assert!(req_str.contains("grant_type=authorization_code"));
                    format!(
                        r#"{{"access_token":"at_1","refresh_token":"rt_1","expires_in":3600,"client_id":"oaiapp_abc","id_token":"{fake_jwt_clone}"}}"#
                    )
                } else {
                    assert!(req_str.contains("grant_type=refresh_token"));
                    r#"{"access_token":"at_2","refresh_token":"rt_2","expires_in":3600}"#
                        .to_string()
                };
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_json.len(),
                    resp_json
                );
                let _ = sock.write_all(http.as_bytes()).await;
            }
        });

        let client = Client::new();
        let token_url = format!("http://{addr}/oauth/token");
        let sess = exchange_openai_siwc_code(
            &client,
            &token_url,
            "auth_code_1",
            Some("oaiapp_abc"),
            "http://127.0.0.1:9999/auth/openai/callback",
            "verifier_1",
            "host_uuid_1",
        )
        .await
        .expect("exchange");
        assert_eq!(sess.client_id, "oaiapp_abc");
        assert_eq!(sess.access_token, "at_1");
        assert_eq!(sess.account_email.as_deref(), Some("alice@example.com"));
        assert_eq!(sess.plan_type.as_deref(), Some("pro"));

        let refreshed = refresh_openai_siwc_token(&client, &token_url, &sess)
            .await
            .expect("refresh");
        assert_eq!(refreshed.access_token, "at_2");
        assert_eq!(refreshed.refresh_token, "rt_2");
        assert_eq!(
            refreshed.account_email.as_deref(),
            Some("alice@example.com")
        );

        // Privacy mode & master toggle gate token injection
        let settings = make_settings();
        save_openai_siwc_session(&settings, &refreshed);
        assert_eq!(
            ensure_fresh_openai_siwc_token(&client, &settings)
                .await
                .unwrap(),
            None
        );
        set_experimental_subscription_auth_enabled(&settings, true);
        assert_eq!(
            ensure_fresh_openai_siwc_token(&client, &settings)
                .await
                .unwrap()
                .as_deref(),
            Some("at_2")
        );
        settings.set_total_privacy_mode(true);
        assert_eq!(
            ensure_fresh_openai_siwc_token(&client, &settings)
                .await
                .unwrap(),
            None
        );
    }

    #[test]
    fn friendly_siwc_errors_and_cli_presets_work() {
        assert!(
            friendly_openai_siwc_error(
                403,
                r#"{"error":"subscription_sharing_user_not_eligible"}"#
            )
            .unwrap()
            .contains("eligible")
        );
        assert!(
            friendly_openai_siwc_error(
                429,
                r#"{"error":"subscription_sharing_usage_limit_exceeded"}"#
            )
            .unwrap()
            .contains("usage cap")
        );
        assert_eq!(SUBSCRIPTION_CLI_PRESETS.len(), 3);
        let settings = make_settings();
        let claude = subscription_cli_preset("claude-code").unwrap();
        ensure_subscription_instance_configured(
            &settings,
            claude.instance_id,
            "cli-agent",
            claude.default_model,
            Some(claude.command_template),
            true,
        );
        assert_eq!(settings.current_service_id(), CLAUDE_CODE_INSTANCE_ID);
        assert_eq!(
            settings.instance_base_url(CLAUDE_CODE_INSTANCE_ID),
            "claude -p --output-format text"
        );
        remove_subscription_instance(&settings, CLAUDE_CODE_INSTANCE_ID);
        assert!(
            !settings
                .configured_service_instances()
                .iter()
                .any(|i| i.instance_id == CLAUDE_CODE_INSTANCE_ID)
        );
    }
}
