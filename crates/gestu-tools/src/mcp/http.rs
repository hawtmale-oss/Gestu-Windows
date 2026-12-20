use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gestu_llm::sse::SseDecoder;
use reqwest::Client;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::mcp::models::{
    JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, McpCallToolResult, McpListToolsResult,
    McpToolInfo,
};

pub struct HttpMcpClient {
    url: String,
    headers: BTreeMap<String, String>,
    client: Client,
    next_id: AtomicU64,
    session_id: Mutex<Option<String>>,
    protocol_version: Mutex<Option<String>>,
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
        }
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
        if let Some(pv) = res
            .result
            .as_ref()
            .and_then(|r| r.get("protocolVersion"))
            .and_then(|v| v.as_str())
        {
            *self.protocol_version.lock().await = Some(pv.to_string());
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
        let res = self.send_request("tools/list", Some(json!({}))).await?;
        let val = res.result.unwrap_or_else(|| json!({ "tools": [] }));
        let parsed: McpListToolsResult =
            serde_json::from_value(val).map_err(|e| format!("Invalid tools/list payload: {e}"))?;
        Ok(parsed.tools)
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

    async fn post_json(&self, body: &Value) -> Result<String, String> {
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
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!(
                "HTTP {}: {}",
                status.as_u16(),
                text.chars().take(240).collect::<String>()
            ));
        }
        Ok(text)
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
    // Try SSE line decoding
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
