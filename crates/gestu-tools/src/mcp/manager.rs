use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use gestu_llm::stream::ToolSchema;
use gestu_storage::models::{McpServerConfig, McpTransportType};
use gestu_storage::settings::AppSettings;
use serde_json::{Value, json};
use tokio::sync::RwLock;

use crate::mcp::http::HttpMcpClient;
use crate::mcp::stdio::StdioMcpSession;
use crate::registry::{AttachToJobFn, DynamicTool, ToolRegistry};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpServerStatus {
    Connected(usize),
    Error(String),
    Disconnected,
}

enum ClientHandle {
    Http(Arc<HttpMcpClient>),
    Stdio(Arc<StdioMcpSession>),
}

type StderrRingMap = HashMap<String, Arc<std::sync::Mutex<VecDeque<String>>>>;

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
                            schema: ToolSchema {
                                name: namespaced,
                                description: desc,
                                parameters: params,
                            },
                            runner,
                        }));
                    }
                    if let ClientHandle::Stdio(s) = handle_arc.as_ref() {
                        self.sessions
                            .write()
                            .await
                            .insert(cfg.id.clone(), ClientHandle::Stdio(s.clone()));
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
            if let ClientHandle::Stdio(s) = h {
                s.close().await;
            }
        }
        self.statuses.write().await.clear();
        self.stderr_logs.write().await.clear();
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
                let c = Arc::new(HttpMcpClient::new(cfg.url.clone(), cfg.headers.clone()));
                c.initialize().await?;
                let tools = c.list_tools().await?;
                Ok((ClientHandle::Http(c), tools))
            }
            McpTransportType::Stdio => {
                let s = Arc::new(
                    StdioMcpSession::spawn_with_job(
                        &cfg.command,
                        &cfg.args,
                        &cfg.env,
                        self.attach_child_pid.as_ref(),
                    )
                    .await?,
                );
                self.stderr_logs
                    .write()
                    .await
                    .insert(cfg.id.clone(), s.stderr_ring());
                s.initialize().await?;
                let tools = s.list_tools().await?;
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
