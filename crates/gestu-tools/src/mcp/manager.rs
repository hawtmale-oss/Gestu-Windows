use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock, RwLock as StdRwLock};

use gestu_llm::stream::ToolSchema;
use gestu_storage::models::{McpServerConfig, McpTransportType};
use gestu_storage::settings::AppSettings;
use serde_json::{Value, json};
use tokio::sync::RwLock;

use crate::mcp::http::HttpMcpClient;
use crate::mcp::stdio::StdioMcpSession;
use crate::registry::{AttachToJobFn, DynamicTool, Tool, ToolContext, ToolEffect, ToolRegistry};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpServerStatus {
    Connected(usize),
    Error(String),
    Disconnected,
}

#[derive(Clone)]
enum ClientHandle {
    Http(Arc<HttpMcpClient>),
    Stdio(Arc<StdioMcpSession>),
}

type StderrRingMap = HashMap<String, Arc<std::sync::Mutex<VecDeque<String>>>>;

static GLOBAL_MCP_MANAGER: OnceLock<StdRwLock<Option<Arc<McpServerManager>>>> = OnceLock::new();

pub fn set_global_mcp_manager(mgr: Arc<McpServerManager>) {
    let slot = GLOBAL_MCP_MANAGER.get_or_init(|| StdRwLock::new(None));
    if let Ok(mut g) = slot.write() {
        *g = Some(mgr);
    }
}

pub fn global_mcp_manager() -> Option<Arc<McpServerManager>> {
    GLOBAL_MCP_MANAGER
        .get()
        .and_then(|slot| slot.read().ok().and_then(|g| g.clone()))
}

pub struct McpServerManager {
    settings: AppSettings,
    sessions: Arc<RwLock<HashMap<String, ClientHandle>>>,
    statuses: Arc<RwLock<HashMap<String, McpServerStatus>>>,
    stderr_logs: Arc<RwLock<StderrRingMap>>,
    attach_child_pid: Option<AttachToJobFn>,
}

impl McpServerManager {
    pub fn new(settings: AppSettings) -> Self {
        Self {
            settings,
            sessions: Arc::new(RwLock::new(HashMap::new())),
            statuses: Arc::new(RwLock::new(HashMap::new())),
            stderr_logs: Arc::new(RwLock::new(HashMap::new())),
            attach_child_pid: None,
        }
    }

    pub fn with_attach_child_pid(mut self, attach: AttachToJobFn) -> Self {
        self.attach_child_pid = Some(attach);
        self
    }

    pub fn with_optional_attach_child_pid(mut self, attach: Option<AttachToJobFn>) -> Self {
        self.attach_child_pid = attach;
        self
    }

    pub async fn status_snapshot(&self) -> HashMap<String, McpServerStatus> {
        self.statuses.read().await.clone()
    }

    /// Returns a snapshot of bounded `stderr` diagnostic lines captured for a given MCP server id.
    pub async fn stderr_logs(&self, server_id: &str) -> Vec<String> {
        let ring = {
            let guard = self.stderr_logs.read().await;
            guard.get(server_id).cloned()
        };
        match ring {
            Some(r) => r
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned()
                .collect(),
            None => Vec::new(),
        }
    }

    /// Returns a snapshot of bounded `stderr` diagnostic lines for all stdio MCP servers.
    pub async fn all_stderr_logs(&self) -> HashMap<String, Vec<String>> {
        let rings: Vec<(String, Arc<std::sync::Mutex<VecDeque<String>>>)> = {
            let guard = self.stderr_logs.read().await;
            guard.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        rings
            .into_iter()
            .map(|(id, r)| {
                let lines = r
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .cloned()
                    .collect();
                (id, lines)
            })
            .collect()
    }

    pub async fn sync_all(&self, registry: &ToolRegistry) {
        self.disconnect_all().await;
        if gestu_llm::pro::is_feature_locked_now(
            gestu_llm::pro::ProFeature::McpServers,
            &self.settings,
        ) {
            for cfg in self.settings.mcp_servers() {
                self.statuses
                    .write()
                    .await
                    .insert(cfg.id, McpServerStatus::Disconnected);
            }
            registry.set_mcp_tools(Vec::new());
            return;
        }
        let servers = self.settings.mcp_servers();
        let mut all_dynamic = Vec::new();

        for cfg in servers {
            if !cfg.is_enabled {
                self.statuses
                    .write()
                    .await
                    .insert(cfg.id.clone(), McpServerStatus::Disconnected);
                continue;
            }
            match self.connect_one(&cfg).await {
                Ok((handle, tools)) => {
                    let count = tools.len();
                    self.statuses
                        .write()
                        .await
                        .insert(cfg.id.clone(), McpServerStatus::Connected(count));
                    // Store BOTH Http and Stdio sessions so resources/prompts remain reachable
                    // even for servers exposing zero tools!
                    self.sessions
                        .write()
                        .await
                        .insert(cfg.id.clone(), handle.clone());
                    let handle_arc = Arc::new(handle);
                    for t in tools {
                        let tool_name_raw = t.name.clone();
                        let namespaced = sanitize_mcp_tool_name(&cfg.name, &tool_name_raw);
                        let desc = t.description.unwrap_or_else(|| {
                            format!("MCP tool {tool_name_raw} from {}", cfg.name)
                        });
                        let params = t
                            .input_schema
                            .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                        let read_only_hint = t
                            .annotations
                            .as_ref()
                            .and_then(|a| a.read_only_hint)
                            .unwrap_or(false);
                        let destructive_hint = t
                            .annotations
                            .as_ref()
                            .and_then(|a| a.destructive_hint)
                            .unwrap_or(false);
                        let h = handle_arc.clone();
                        let runner: crate::registry::ToolRunner = Arc::new(move |args: Value| {
                            let h2 = h.clone();
                            let tn = tool_name_raw.clone();
                            Box::pin(async move {
                                let res = match h2.as_ref() {
                                    ClientHandle::Http(c) => c.call_tool(&tn, args).await,
                                    ClientHandle::Stdio(s) => s.call_tool(&tn, args).await,
                                };
                                match res {
                                    Ok(ok) => json!({
                                        "success": !ok.is_error,
                                        "isError": ok.is_error,
                                        "content": ok.as_text(),
                                    }),
                                    Err(e) => {
                                        json!({ "success": false, "isError": true, "error": e })
                                    }
                                }
                            })
                        });
                        all_dynamic.push(Arc::new(DynamicTool {
                            server: Some(crate::registry::McpRegistration::from(&cfg)),
                            id: namespaced.clone(),
                            server_name: cfg.name.clone(),
                            require_confirmation: cfg.require_write_confirmation,
                            read_only_hint,
                            destructive_hint,
                            schema: ToolSchema {
                                name: namespaced,
                                description: desc,
                                parameters: params,
                            },
                            runner,
                        }));
                    }
                }
                Err(err) => {
                    self.statuses
                        .write()
                        .await
                        .insert(cfg.id.clone(), McpServerStatus::Error(err));
                }
            }
        }
        registry.set_mcp_tools(all_dynamic);
    }

    pub async fn disconnect_all(&self) {
        let mut guard = self.sessions.write().await;
        for (_, h) in guard.drain() {
            match h {
                ClientHandle::Stdio(s) => s.close().await,
                ClientHandle::Http(c) => c.close().await,
            }
        }
        self.statuses.write().await.clear();
        self.stderr_logs.write().await.clear();
    }

    async fn resolve_session(&self, server: &str) -> Result<(String, ClientHandle), String> {
        let needle = server.trim().to_ascii_lowercase();
        let servers = self.settings.mcp_servers();
        let sessions = self.sessions.read().await;
        for (id, h) in sessions.iter() {
            let name_match = servers
                .iter()
                .find(|s| s.id == *id)
                .is_some_and(|s| s.name.eq_ignore_ascii_case(&needle));
            if id.eq_ignore_ascii_case(&needle) || name_match {
                return Ok((id.clone(), h.clone()));
            }
        }
        Err(format!("MCP server '{server}' is not connected."))
    }

    pub async fn list_all_resources(&self, server_filter: Option<&str>) -> Value {
        let targets: Vec<(String, ClientHandle)> = {
            let sessions = self.sessions.read().await;
            sessions.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        let servers = self.settings.mcp_servers();
        let mut out = Vec::new();
        for (sid, h) in targets {
            let sname = servers
                .iter()
                .find(|s| s.id == sid)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| sid.clone());
            if let Some(f) = server_filter.map(str::trim).filter(|s| !s.is_empty())
                && !sid.eq_ignore_ascii_case(f)
                && !sname.eq_ignore_ascii_case(f)
            {
                continue;
            }
            let res = match &h {
                ClientHandle::Http(c) => c.list_resources().await,
                ClientHandle::Stdio(s) => s.list_resources().await,
            };
            if let Ok(list) = res {
                for r in list {
                    out.push(json!({
                        "server_id": sid,
                        "server": sname,
                        "uri": r.uri,
                        "name": r.name,
                        "description": r.description,
                        "mime_type": r.mime_type,
                    }));
                }
            }
        }
        json!({ "success": true, "count": out.len(), "resources": out })
    }

    pub async fn read_resource(&self, server: &str, uri: &str) -> Result<Value, String> {
        let (sid, h) = self.resolve_session(server).await?;
        let res = match h {
            ClientHandle::Http(c) => c.read_resource(uri).await?,
            ClientHandle::Stdio(s) => s.read_resource(uri).await?,
        };
        Ok(json!({
            "success": true,
            "server_id": sid,
            "uri": uri,
            "contents": res.contents,
        }))
    }

    pub async fn list_all_prompts(&self, server_filter: Option<&str>) -> Value {
        let targets: Vec<(String, ClientHandle)> = {
            let sessions = self.sessions.read().await;
            sessions.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        let servers = self.settings.mcp_servers();
        let mut out = Vec::new();
        for (sid, h) in targets {
            let sname = servers
                .iter()
                .find(|s| s.id == sid)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| sid.clone());
            if let Some(f) = server_filter.map(str::trim).filter(|s| !s.is_empty())
                && !sid.eq_ignore_ascii_case(f)
                && !sname.eq_ignore_ascii_case(f)
            {
                continue;
            }
            let res = match &h {
                ClientHandle::Http(c) => c.list_prompts().await,
                ClientHandle::Stdio(s) => s.list_prompts().await,
            };
            if let Ok(list) = res {
                for p in list {
                    out.push(json!({
                        "server_id": sid,
                        "server": sname,
                        "name": p.name,
                        "description": p.description,
                        "arguments": p.arguments,
                    }));
                }
            }
        }
        json!({ "success": true, "count": out.len(), "prompts": out })
    }

    pub async fn get_prompt(
        &self,
        server: &str,
        name: &str,
        arguments: Value,
    ) -> Result<Value, String> {
        let (sid, h) = self.resolve_session(server).await?;
        let res = match h {
            ClientHandle::Http(c) => c.get_prompt(name, arguments).await?,
            ClientHandle::Stdio(s) => s.get_prompt(name, arguments).await?,
        };
        Ok(json!({
            "success": true,
            "server_id": sid,
            "name": name,
            "description": res.description,
            "messages": res.messages,
        }))
    }

    async fn connect_one(
        &self,
        cfg: &McpServerConfig,
    ) -> Result<(ClientHandle, Vec<crate::mcp::models::McpToolInfo>), String> {
        match cfg.resolved_transport() {
            McpTransportType::Http => {
                if self.settings.total_privacy_mode() {
                    return Err(
                        "Blocked by Total Privacy Mode: HTTP MCP connections are disabled (local stdio MCP servers remain allowed).".to_string(),
                    );
                }
                let c = Arc::new(
                    HttpMcpClient::new(cfg.url.clone(), cfg.headers.clone()).with_oauth(
                        cfg.id.clone(),
                        cfg.oauth.clone(),
                        self.settings.clone(),
                    ),
                );
                c.initialize().await?;
                let tools = c.list_tools().await.unwrap_or_default();
                Ok((ClientHandle::Http(c), tools))
            }
            McpTransportType::Stdio => {
                let cwd = (!cfg.cwd.trim().is_empty()).then_some(cfg.cwd.as_str());
                let s = Arc::new(
                    StdioMcpSession::spawn_with_job_and_cwd(
                        &cfg.command,
                        &cfg.args,
                        &cfg.env,
                        self.attach_child_pid.as_ref(),
                        cwd,
                    )
                    .await?,
                );
                self.stderr_logs
                    .write()
                    .await
                    .insert(cfg.id.clone(), s.stderr_ring());
                s.initialize().await?;
                let tools = s.list_tools().await.unwrap_or_default();
                Ok((ClientHandle::Stdio(s), tools))
            }
        }
    }
}

pub fn sanitize_mcp_tool_name(server: &str, tool: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect::<String>()
            .trim_matches('_')
            .to_string()
    };
    format!("mcp_{}_{}", clean(server), clean(tool))
}

// --- Built-in MCP Resource & Prompt Tools ------------------------------------

pub fn mcp_protocol_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(McpListResourcesTool),
        Arc::new(McpReadResourceTool),
        Arc::new(McpListPromptsTool),
        Arc::new(McpGetPromptTool),
    ]
}

fn check_mcp_available(ctx: &ToolContext) -> Result<Arc<McpServerManager>, Value> {
    if gestu_llm::pro::is_feature_locked_now(
        gestu_llm::pro::ProFeature::McpServers,
        &ctx.settings,
    ) {
        return Err(json!({
            "success": false,
            "error": "MCP servers require Gestu Pro."
        }));
    }
    global_mcp_manager().ok_or_else(|| {
        json!({
            "success": false,
            "error": "MCP server manager is not initialized in this runtime."
        })
    })
}

struct McpListResourcesTool;
impl Tool for McpListResourcesTool {
    fn id(&self) -> &'static str {
        "mcp_list_resources"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List resources exposed by connected MCP servers.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string", "description": "Optional server ID or name filter" }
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
            let mgr = match check_mcp_available(ctx) {
                Ok(m) => m,
                Err(e) => return e,
            };
            mgr.list_all_resources(args.get("server").and_then(|v| v.as_str()))
                .await
        })
    }
}

struct McpReadResourceTool;
impl Tool for McpReadResourceTool {
    fn id(&self) -> &'static str {
        "mcp_read_resource"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Read a resource URI from a connected MCP server.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string" },
                    "uri": { "type": "string" }
                },
                "required": ["server", "uri"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let mgr = match check_mcp_available(ctx) {
                Ok(m) => m,
                Err(e) => return e,
            };
            let server = args.get("server").and_then(|v| v.as_str()).unwrap_or("");
            let uri = args.get("uri").and_then(|v| v.as_str()).unwrap_or("");
            match mgr.read_resource(server, uri).await {
                Ok(v) => v,
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

struct McpListPromptsTool;
impl Tool for McpListPromptsTool {
    fn id(&self) -> &'static str {
        "mcp_list_prompts"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List reusable prompt templates exposed by connected MCP servers.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string", "description": "Optional server ID or name filter" }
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
            let mgr = match check_mcp_available(ctx) {
                Ok(m) => m,
                Err(e) => return e,
            };
            mgr.list_all_prompts(args.get("server").and_then(|v| v.as_str()))
                .await
        })
    }
}

struct McpGetPromptTool;
impl Tool for McpGetPromptTool {
    fn id(&self) -> &'static str {
        "mcp_get_prompt"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Fetch a named prompt template from a connected MCP server.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string" },
                    "name": { "type": "string" },
                    "arguments": { "type": "object" }
                },
                "required": ["server", "name"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let mgr = match check_mcp_available(ctx) {
                Ok(m) => m,
                Err(e) => return e,
            };
            let server = args.get("server").and_then(|v| v.as_str()).unwrap_or("");
            let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let prompt_args = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match mgr.get_prompt(server, name, prompt_args).await {
                Ok(v) => v,
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}
