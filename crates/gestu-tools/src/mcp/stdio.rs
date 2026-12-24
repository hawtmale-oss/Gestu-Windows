use std::collections::{BTreeMap, HashMap, VecDeque};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;

use crate::mcp::models::{
    JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, McpCallToolResult, McpGetPromptResult,
    McpInitializeResult, McpListPromptsResult, McpListResourceTemplatesResult,
    McpListResourcesResult, McpListToolsResult, McpPrompt, McpReadResourceResult, McpResource,
    McpResourceTemplate, McpServerCapabilities, McpToolInfo,
};
use crate::registry::AttachToJobFn;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Maximum number of diagnostic `stderr` lines retained per stdio MCP server.
pub const MAX_STDERR_LINES: usize = 200;
const MAX_STDERR_LINE_BYTES: usize = 2048;

pub struct StdioMcpSession {
    stdin: Arc<Mutex<ChildStdin>>,
    child: Arc<std::sync::Mutex<Option<Child>>>,
    child_pid: Option<u32>,
    pending: Arc<std::sync::Mutex<HashMap<u64, oneshot::Sender<JsonRpcResponse>>>>,
    stderr_logs: Arc<std::sync::Mutex<VecDeque<String>>>,
    reader_tasks: std::sync::Mutex<Vec<JoinHandle<()>>>,
    capabilities: Mutex<McpServerCapabilities>,
    closed: Arc<AtomicBool>,
    next_id: AtomicU64,
}

impl StdioMcpSession {
    pub async fn spawn(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
    ) -> Result<Self, String> {
        Self::spawn_with_job_and_cwd(command, args, env, None, None).await
    }

    pub async fn spawn_with_job(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        attach_child_pid: Option<&AttachToJobFn>,
    ) -> Result<Self, String> {
        Self::spawn_with_job_and_cwd(command, args, env, attach_child_pid, None).await
    }

    pub async fn spawn_with_job_and_cwd(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        attach_child_pid: Option<&AttachToJobFn>,
        cwd: Option<&str>,
    ) -> Result<Self, String> {
        let mut cmd = Command::new(command);
        cmd.args(args)
            .envs(env)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.current_dir(dir);
        }
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn MCP server '{command}': {e}"))?;
        let child_pid = child.id();
        if let Some(pid) = child_pid
            && let Some(attach) = attach_child_pid
        {
            attach(pid);
        }

        let stdin = child.stdin.take().ok_or("Missing child stdin")?;
        let stdout = child.stdout.take().ok_or("Missing child stdout")?;
        let stderr = child.stderr.take().ok_or("Missing child stderr")?;

        let pending: Arc<std::sync::Mutex<HashMap<u64, oneshot::Sender<JsonRpcResponse>>>> =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        let stderr_logs: Arc<std::sync::Mutex<VecDeque<String>>> = Arc::new(std::sync::Mutex::new(
            VecDeque::with_capacity(MAX_STDERR_LINES),
        ));
        let closed = Arc::new(AtomicBool::new(false));

        let pending_reader = pending.clone();
        let closed_reader = closed.clone();
        let stdout_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(resp) = serde_json::from_str::<JsonRpcResponse>(trimmed)
                    && let Some(id) = resp.id.as_ref().and_then(|v| v.as_u64())
                {
                    let tx = {
                        let mut map = pending_reader.lock().unwrap_or_else(|e| e.into_inner());
                        map.remove(&id)
                    };
                    if let Some(sender) = tx {
                        let _ = sender.send(resp);
                    }
                }
            }
            closed_reader.store(true, Ordering::SeqCst);
            let mut map = pending_reader.lock().unwrap_or_else(|e| e.into_inner());
            map.clear();
        });

        let stderr_ring = stderr_logs.clone();
        let stderr_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            while let Ok(Some(line)) = read_bounded_line(&mut reader, MAX_STDERR_LINE_BYTES).await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let mut ring = stderr_ring.lock().unwrap_or_else(|e| e.into_inner());
                if ring.len() >= MAX_STDERR_LINES {
                    ring.pop_front();
                }
                ring.push_back(trimmed.to_string());
            }
        });

        Ok(Self {
            stdin: Arc::new(Mutex::new(stdin)),
            child: Arc::new(std::sync::Mutex::new(Some(child))),
            child_pid,
            pending,
            stderr_logs,
            reader_tasks: std::sync::Mutex::new(vec![stdout_task, stderr_task]),
            capabilities: Mutex::new(McpServerCapabilities::default()),
            closed,
            next_id: AtomicU64::new(1),
        })
    }

    pub async fn capabilities(&self) -> McpServerCapabilities {
        self.capabilities.lock().await.clone()
    }

    pub fn child_pid(&self) -> Option<u32> {
        self.child_pid
    }

    pub fn stderr_snapshot(&self) -> Vec<String> {
        self.stderr_logs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub(crate) fn stderr_ring(&self) -> Arc<std::sync::Mutex<VecDeque<String>>> {
        self.stderr_logs.clone()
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
                Duration::from_secs(60),
            )
            .await?;
        if let Some(result) = res.result.as_ref()
            && let Ok(init) = serde_json::from_value::<McpInitializeResult>(result.clone())
        {
            *self.capabilities.lock().await = init.capabilities;
        }

        let notif = JsonRpcNotification {
            jsonrpc: "2.0",
            method: "notifications/initialized",
            params: None,
        };
        let mut line = serde_json::to_string(&notif).map_err(|e| e.to_string())?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        let _ = stdin.write_all(line.as_bytes()).await;
        let _ = stdin.flush().await;
        Ok(())
    }

    pub async fn list_tools(&self) -> Result<Vec<McpToolInfo>, String> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..20 {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let res = self
                .send_request("tools/list", Some(params), Duration::from_secs(60))
                .await?;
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

    pub async fn list_resources(&self) -> Result<Vec<McpResource>, String> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..20 {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let res = self
                .send_request("resources/list", Some(params), Duration::from_secs(60))
                .await?;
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
            .send_request(
                "resources/templates/list",
                Some(json!({})),
                Duration::from_secs(60),
            )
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
            .send_request(
                "resources/read",
                Some(json!({ "uri": uri })),
                Duration::from_secs(60),
            )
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
        for _ in 0..20 {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let res = self
                .send_request("prompts/list", Some(params), Duration::from_secs(60))
                .await?;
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
                Duration::from_secs(60),
            )
            .await?;
        if let Some(err) = res.error {
            return Err(format!("MCP error {}: {}", err.code, err.message));
        }
        let val = res.result.unwrap_or_else(|| json!({ "messages": [] }));
        serde_json::from_value(val).map_err(|e| format!("Invalid prompts/get result: {e}"))
    }

    pub async fn call_tool(&self, name: &str, args: Value) -> Result<McpCallToolResult, String> {
        let res = self
            .send_request(
                "tools/call",
                Some(json!({ "name": name, "arguments": args })),
                Duration::from_secs(300),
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
        timeout: Duration,
    ) -> Result<JsonRpcResponse, String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("MCP stdio process closed".to_string());
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let req = JsonRpcRequest {
            jsonrpc: "2.0",
            id,
            method,
            params,
        };
        let mut line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
        line.push('\n');

        let (tx, rx) = oneshot::channel();
        {
            let mut map = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            map.insert(id, tx);
        }

        {
            let mut stdin = self.stdin.lock().await;
            if let Err(e) = stdin.write_all(line.as_bytes()).await {
                let mut map = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                map.remove(&id);
                return Err(format!("Failed writing MCP request: {e}"));
            }
            let _ = stdin.flush().await;
        }

        tokio::time::timeout(timeout, rx)
            .await
            .map_err(|_| {
                let mut map = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                map.remove(&id);
                format!("MCP request '{method}' timed out")
            })?
            .map_err(|_| "MCP stdio session terminated".to_string())
    }

    pub async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let child = self.child.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut child) = child {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        for handle in self
            .reader_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            handle.abort();
        }
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

impl Drop for StdioMcpSession {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(mut child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = child.start_kill();
        }
        for handle in self
            .reader_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            handle.abort();
        }
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

async fn read_bounded_line<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    let mut truncated = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let chunk = &available[..pos];
            if buf.len() < max_bytes {
                let take = (max_bytes - buf.len()).min(chunk.len());
                buf.extend_from_slice(&chunk[..take]);
                if take < chunk.len() {
                    truncated = true;
                }
            } else {
                truncated = true;
            }
            reader.consume(pos + 1);
            break;
        } else {
            let len = available.len();
            if buf.len() < max_bytes {
                let take = (max_bytes - buf.len()).min(len);
                buf.extend_from_slice(&available[..take]);
                if take < len {
                    truncated = true;
                }
            } else {
                truncated = true;
            }
            reader.consume(len);
        }
    }
    let mut line = String::from_utf8_lossy(&buf)
        .trim_end_matches('\r')
        .to_string();
    if truncated {
        line.push_str("...[truncated]");
    }
    Ok(Some(line))
}
