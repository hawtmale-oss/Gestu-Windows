use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gestu_llm::sse::SseDecoder;
use gestu_storage::models::McpOAuthConfig;
use gestu_storage::settings::AppSettings;
use reqwest::Client;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::mcp::models::{
    JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, McpCallToolResult, McpGetPromptResult,
    McpInitializeResult, McpListPromptsResult, McpListResourceTemplatesResult,
    McpListResourcesResult, McpListToolsResult, McpPrompt, McpReadResourceResult, McpResource,
    McpResourceTemplate, McpServerCapabilities, McpToolInfo,
};
use crate::mcp::oauth;

const MAX_LIST_PAGES: usize = 20;

pub struct HttpMcpClient {
    url: String,
    headers: BTreeMap<String, String>,
    client: Client,
    next_id: AtomicU64,
    session_id: Mutex<Option<String>>,
    protocol_version: Mutex<Option<String>>,
    capabilities: Mutex<McpServerCapabilities>,
    server_id: Option<String>,
    oauth_cfg: Option<McpOAuthConfig>,
    settings: Option<AppSettings>,
}

impl HttpMcpClient {
    pub fn new(url: String, headers: BTreeMap<String, String>) -> Self {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            url,
            headers,
            client,
            next_id: AtomicU64::new(1),
            session_id: Mutex::new(None),
            protocol_version: Mutex::new(None),
            capabilities: Mutex::new(McpServerCapabilities::default()),
            server_id: None,
            oauth_cfg: None,
            settings: None,
        }
    }

    pub fn with_oauth(
        mut self,
        server_id: String,
        oauth_cfg: Option<McpOAuthConfig>,
        settings: AppSettings,
    ) -> Self {
        self.server_id = Some(server_id);
        self.oauth_cfg = oauth_cfg;
        self.settings = Some(settings);
        self
    }

    pub async fn capabilities(&self) -> McpServerCapabilities {
        self.capabilities.lock().await.clone()
    }

    pub async fn initialize(&self) -> Result<(), String> {
        let res = self
            .send_request(
                "initialize",
                Some(json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "Gestu", "version": env!("CARGO_PKG_VERSION") }
                })),
            )
            .await?;
        if let Some(result) = res.result.as_ref() {
            if let Ok(init) = serde_json::from_value::<McpInitializeResult>(result.clone()) {
                if let Some(pv) = init.protocol_version {
                    *self.protocol_version.lock().await = Some(pv);
                }
                *self.capabilities.lock().await = init.capabilities;
            }
        }
        let notif = JsonRpcNotification {
            jsonrpc: "2.0",
            method: "notifications/initialized",
            params: None,
        };
        let _ = self
            .post_json(&serde_json::to_value(notif).unwrap_or(json!({})))
            .await;
        Ok(())
    }

    pub async fn list_tools(&self) -> Result<Vec<McpToolInfo>, String> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let res = self.send_request("tools/list", Some(params)).await?;
            let val = res.result.unwrap_or_else(|| json!({ "tools": [] }));
            let parsed: McpListToolsResult = serde_json::from_value(val)
                .map_err(|e| format!("Invalid tools/list payload: {e}"))?;
            all.extend(parsed.tools);
            match parsed.next_cursor.filter(|c| !c.trim().is_empty()) {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(all)
    }

    pub async fn call_tool(&self, name: &str, args: Value) -> Result<McpCallToolResult, String> {
        let res = self
            .send_request(
                "tools/call",
                Some(json!({ "name": name, "arguments": args })),
            )
            .await?;
        if let Some(err) = res.error {
            return Err(format!("MCP error {}: {}", err.code, err.message));
        }
        let val = res.result.unwrap_or_else(|| json!({ "content": [] }));
        serde_json::from_value(val).map_err(|e| format!("Invalid tools/call result: {e}"))
    }

    pub async fn list_resources(&self) -> Result<Vec<McpResource>, String> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let res = self.send_request("resources/list", Some(params)).await?;
            if let Some(err) = res.error {
                return Err(format!("MCP error {}: {}", err.code, err.message));
            }
            let val = res.result.unwrap_or_else(|| json!({ "resources": [] }));
            let parsed: McpListResourcesResult = serde_json::from_value(val)
                .map_err(|e| format!("Invalid resources/list payload: {e}"))?;
            all.extend(parsed.resources);
            match parsed.next_cursor.filter(|c| !c.trim().is_empty()) {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(all)
    }

    pub async fn list_resource_templates(&self) -> Result<Vec<McpResourceTemplate>, String> {
        let res = self
            .send_request("resources/templates/list", Some(json!({})))
            .await?;
        if let Some(err) = res.error {
            return Err(format!("MCP error {}: {}", err.code, err.message));
        }
        let val = res
            .result
            .unwrap_or_else(|| json!({ "resourceTemplates": [] }));
        let parsed: McpListResourceTemplatesResult = serde_json::from_value(val)
            .map_err(|e| format!("Invalid resources/templates/list payload: {e}"))?;
        Ok(parsed.resource_templates)
    }

    pub async fn read_resource(&self, uri: &str) -> Result<McpReadResourceResult, String> {
        let res = self
            .send_request("resources/read", Some(json!({ "uri": uri })))
            .await?;
        if let Some(err) = res.error {
            return Err(format!("MCP error {}: {}", err.code, err.message));
        }
        let val = res.result.unwrap_or_else(|| json!({ "contents": [] }));
        serde_json::from_value(val).map_err(|e| format!("Invalid resources/read result: {e}"))
    }

    pub async fn list_prompts(&self) -> Result<Vec<McpPrompt>, String> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let res = self.send_request("prompts/list", Some(params)).await?;
            if let Some(err) = res.error {
                return Err(format!("MCP error {}: {}", err.code, err.message));
            }
            let val = res.result.unwrap_or_else(|| json!({ "prompts": [] }));
            let parsed: McpListPromptsResult = serde_json::from_value(val)
                .map_err(|e| format!("Invalid prompts/list payload: {e}"))?;
            all.extend(parsed.prompts);
            match parsed.next_cursor.filter(|c| !c.trim().is_empty()) {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(all)
    }

    pub async fn get_prompt(
        &self,
        name: &str,
        arguments: Value,
    ) -> Result<McpGetPromptResult, String> {
        let res = self
            .send_request(
                "prompts/get",
                Some(json!({ "name": name, "arguments": arguments })),
            )
            .await?;
        if let Some(err) = res.error {
            return Err(format!("MCP error {}: {}", err.code, err.message));
        }
        let val = res.result.unwrap_or_else(|| json!({ "messages": [] }));
        serde_json::from_value(val).map_err(|e| format!("Invalid prompts/get result: {e}"))
    }

    /// Best-effort Streamable HTTP session termination (`DELETE` with `Mcp-Session-Id`).
    pub async fn close(&self) {
        let sid = self.session_id.lock().await.take();
        let Some(session_id) = sid else {
            return;
        };
        let mut req = self.client.delete(&self.url).header("Mcp-Session-Id", session_id);
        if let Some(pv) = self.protocol_version.lock().await.clone() {
            req = req.header("MCP-Protocol-Version", pv);
        }
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let _ = req.send().await;
    }

    async fn send_request(
        &self,
        method: &str,
        params: Option<Value>,
    ) -> Result<JsonRpcResponse, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let req = JsonRpcRequest {
            jsonrpc: "2.0",
            id,
            method,
            params,
        };
        let body = serde_json::to_value(req).map_err(|e| e.to_string())?;
        let text = self.post_json(&body).await?;
        parse_rpc_reply(&text, id)
    }

    async fn active_bearer(&self) -> Option<String> {
        let (Some(settings), Some(sid)) = (&self.settings, &self.server_id) else {
            return None;
        };
        let mut tok = oauth::load_oauth_token(settings, sid)?;
        if oauth::token_is_expired(&tok)
            && let Some(rf) = tok.refresh_token.clone()
        {
            let total_privacy = settings.total_privacy_mode();
            let endpoint = match self
                .oauth_cfg
                .as_ref()
                .and_then(|c| c.token_endpoint.clone())
            {
                Some(ep) => Some(ep),
                None => oauth::discover_oauth_metadata(&self.client, &self.url, None, total_privacy)
                    .await
                    .ok()
                    .map(|m| m.token_endpoint),
            };
            if let Some(ep) = endpoint
                && let Ok(fresh) = oauth::refresh_token(
                    &self.client,
                    &ep,
                    self.oauth_cfg.as_ref().and_then(|c| c.client_id.as_deref()),
                    &rf,
                    total_privacy,
                )
                .await
            {
                oauth::save_oauth_token(settings, sid, &fresh);
                tok = fresh;
            }
        }
        Some(tok.access_token)
    }

    async fn try_refresh_after_401(&self, www_auth: Option<&str>) -> Result<String, String> {
        let (Some(settings), Some(sid)) = (&self.settings, &self.server_id) else {
            return Err("No OAuth configuration attached to this MCP server.".into());
        };
        let total_privacy = settings.total_privacy_mode();
        if total_privacy {
            return Err("Blocked by Total Privacy Mode: MCP OAuth refresh disabled.".into());
        }
        let current = oauth::load_oauth_token(settings, sid)
            .ok_or_else(|| "MCP server returned 401 and no OAuth token is saved.".to_string())?;
        let rf = current
            .refresh_token
            .ok_or_else(|| "MCP server returned 401 and saved token has no refresh_token.".to_string())?;
        let prm_url = www_auth.and_then(oauth::parse_www_authenticate_resource_metadata);
        let token_endpoint = match self
            .oauth_cfg
            .as_ref()
            .and_then(|c| c.token_endpoint.clone())
        {
            Some(ep) => ep,
            None => oauth::discover_oauth_metadata(
                &self.client,
                &self.url,
                prm_url.as_deref(),
                total_privacy,
            )
            .await?
            .token_endpoint,
        };
        let fresh = oauth::refresh_token(
            &self.client,
            &token_endpoint,
            self.oauth_cfg.as_ref().and_then(|c| c.client_id.as_deref()),
            &rf,
            total_privacy,
        )
        .await?;
        oauth::save_oauth_token(settings, sid, &fresh);
        Ok(fresh.access_token)
    }

    async fn post_json(&self, body: &Value) -> Result<String, String> {
        let mut bearer = self.active_bearer().await;
        for attempt in 0..2 {
            let mut req = self
                .client
                .post(&self.url)
                .header("Accept", "application/json, text/event-stream")
                .json(body);
            if let Some(sid) = self.session_id.lock().await.clone() {
                req = req.header("Mcp-Session-Id", sid);
            }
            if let Some(pv) = self.protocol_version.lock().await.clone() {
                req = req.header("MCP-Protocol-Version", pv);
            }
            let has_explicit_auth = self
                .headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("authorization"));
            if !has_explicit_auth
                && let Some(ref tok) = bearer
            {
                req = req.bearer_auth(tok);
            }
            for (k, v) in &self.headers {
                req = req.header(k.as_str(), v.as_str());
            }
            let resp = req.send().await.map_err(|e| e.to_string())?;
            if let Some(sid) = resp
                .headers()
                .get("Mcp-Session-Id")
                .and_then(|v| v.to_str().ok())
            {
                *self.session_id.lock().await = Some(sid.to_string());
            }
            let status = resp.status();
            if status.as_u16() == 401 && attempt == 0 && !has_explicit_auth {
                let www = resp
                    .headers()
                    .get("www-authenticate")
                    .and_then(|v| v.to_str().ok())
                    .map(ToString::to_string);
                if let Ok(fresh) = self.try_refresh_after_401(www.as_deref()).await {
                    bearer = Some(fresh);
                    continue;
                }
            }
            let text = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                return Err(format!(
                    "HTTP {}: {}",
                    status.as_u16(),
                    text.chars().take(240).collect::<String>()
                ));
            }
            return Ok(text);
        }
        Err("MCP HTTP request failed after OAuth retry.".into())
    }
}

fn parse_rpc_reply(raw: &str, expected_id: u64) -> Result<JsonRpcResponse, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(JsonRpcResponse {
            id: Some(json!(expected_id)),
            result: Some(json!({})),
            error: None,
        });
    }
    if let Ok(single) = serde_json::from_str::<JsonRpcResponse>(trimmed) {
        return Ok(single);
    }
    if let Ok(batch) = serde_json::from_str::<Vec<JsonRpcResponse>>(trimmed)
        && let Some(found) = batch
            .into_iter()
            .find(|r| r.id.as_ref().and_then(|v| v.as_u64()) == Some(expected_id))
    {
        return Ok(found);
    }
    let mut dec = SseDecoder::new();
    let mut last_match = None;
    for line in trimmed.lines() {
        if let Some(ev) = dec.feed(line)
            && let Ok(r) = serde_json::from_str::<JsonRpcResponse>(&ev.data)
            && (r.id.as_ref().and_then(|v| v.as_u64()) == Some(expected_id) || last_match.is_none())
        {
            last_match = Some(r);
        }
    }
    if let Some(ev) = dec.flush()
        && let Ok(r) = serde_json::from_str::<JsonRpcResponse>(&ev.data)
    {
        last_match = Some(r);
    }
    last_match.ok_or_else(|| "MCP HTTP response did not carry a JSON-RPC reply".to_string())
}
