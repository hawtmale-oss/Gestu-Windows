use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use gestu_llm::engine::{ToolExecutionOutput, ToolExecutor};
use gestu_llm::stream::ToolSchema;
use gestu_storage::models::{ToolCallRecord, TrustLedgerEntry};
use gestu_storage::settings::AppSettings;
use gestu_storage::{CommitmentStore, MemoryStore, TaskStore, TrustLedgerStore};
use serde_json::{Value, json};

use crate::gates::ConsentGates;
use crate::tool_results::{TOOL_RESULT_SPILL_THRESHOLD_CHARS, ToolResultStore};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolEffect {
    ReadOnly,
    LocalState,
    World,
}

/// Outcome of evaluating [`ToolPolicy`] before dispatching a tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolPolicyDecision {
    Allow,
    Deny(String),
}

impl ToolPolicyDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow)
    }
}

/// Centralized safety and unattended-execution policy (mirrors Android `ToolPolicy.kt`).
///
/// Enforced upfront in [`ToolRegistry::invoke_by_name_with_id`] so background/unattended runs
/// fail fast with an explicit policy error instead of blocking for 120s waiting on an interactive
/// confirmation banner nobody is present to answer.
pub struct ToolPolicy;

impl ToolPolicy {
    /// Returns `true` when unattended runs have elevated host/destructive permission via
    /// `full_access_mode` or (`root_access_enabled` && `unattended_root_allowed`).
    pub fn is_elevated_unattended_allowed(settings: &AppSettings) -> bool {
        settings.is_full_access_mode()
            || (settings.is_root_access_enabled() && settings.is_unattended_root_allowed())
    }

    /// Evaluates whether a built-in tool call may execute under the current attended/unattended
    /// context and settings.
    pub fn evaluate_builtin(
        tool_id: &str,
        effect: ToolEffect,
        settings: &AppSettings,
        unattended: bool,
    ) -> ToolPolicyDecision {
        if !unattended {
            return ToolPolicyDecision::Allow;
        }

        let canonical = resolve_tool_alias(tool_id);

        // Desktop GUI control & screen automation always require interactive presence unless
        // full_access_mode is explicitly enabled.
        if canonical.starts_with("desktop_") {
            if settings.is_full_access_mode() {
                return ToolPolicyDecision::Allow;
            }
            return ToolPolicyDecision::Deny(format!(
                "Blocked by unattended ToolPolicy: desktop GUI tool '{canonical}' requires interactive approval (or full_access_mode)."
            ));
        }

        // External email send / delete / account mutation require explicit full_access_mode when unattended.
        if matches!(canonical, "send_email" | "delete_email" | "setup_email") {
            if settings.is_full_access_mode() {
                return ToolPolicyDecision::Allow;
            }
            return ToolPolicyDecision::Deny(format!(
                "Blocked by unattended ToolPolicy: email mutation tool '{canonical}' requires interactive approval (or full_access_mode)."
            ));
        }

        // Explicitly safe unattended world tools (user reminders, commitments, task scheduling).
        if matches!(
            canonical,
            "send_notification" | "schedule_task" | "create_commitment" | "complete_commitment"
        ) {
            return ToolPolicyDecision::Allow;
        }

        // Destructive local/world operations require unattended elevation (full_access_mode or
        // root_access_enabled + unattended_root_allowed).
        let is_destructive = effect == ToolEffect::World || canonical == "memory_forget";
        if is_destructive {
            if Self::is_elevated_unattended_allowed(settings) {
                return ToolPolicyDecision::Allow;
            }
            return ToolPolicyDecision::Deny(format!(
                "Blocked by unattended ToolPolicy: '{canonical}' is a destructive/world tool and requires full_access_mode or unattended_root_allowed."
            ));
        }

        ToolPolicyDecision::Allow
    }

    /// Evaluates whether a dynamic MCP tool may execute under the current attended/unattended
    /// context and settings.
    pub fn evaluate_mcp(
        tool: &DynamicTool,
        settings: &AppSettings,
        unattended: bool,
    ) -> ToolPolicyDecision {
        if !unattended || !tool.require_confirmation {
            return ToolPolicyDecision::Allow;
        }
        if settings.is_full_access_mode() {
            return ToolPolicyDecision::Allow;
        }
        ToolPolicyDecision::Deny(format!(
            "Blocked by unattended ToolPolicy: MCP write tool '{}' (server '{}') requires interactive confirmation (or full_access_mode).",
            tool.id, tool.server_name
        ))
    }
}

pub type AttachToJobFn = Arc<dyn Fn(u32) + Send + Sync>;

pub struct ToolContext {
    pub settings: AppSettings,
    pub data_dir: PathBuf,
    pub workspace_dir: PathBuf,
    pub conversation_id: Option<String>,
    pub unattended: bool,
    pub pinned_notes: Arc<std::sync::Mutex<String>>,
    pub http_client: reqwest::Client,
    pub memory_store: Arc<MemoryStore>,
    pub task_store: Arc<TaskStore>,
    pub commitment_store: Arc<CommitmentStore>,
    pub trust_ledger: Arc<TrustLedgerStore>,
    pub gates: Option<Arc<ConsentGates>>,
    pub attach_child_pid: Option<AttachToJobFn>,
}

pub trait Tool: Send + Sync {
    fn id(&self) -> &'static str;
    fn effect(&self) -> ToolEffect;
    fn schema(&self) -> ToolSchema;
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>>;
}

pub type ToolRunner =
    Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = Value> + Send>> + Send + Sync>;

pub struct DynamicTool {
    pub id: String,
    pub server_name: String,
    pub require_confirmation: bool,
    pub schema: ToolSchema,
    pub runner: ToolRunner,
}

pub struct ToolRegistry {
    pub context: Arc<ToolContext>,
    builtin: Vec<Arc<dyn Tool>>,
    mcp_tools: Arc<RwLock<Vec<Arc<DynamicTool>>>>,
    loaded_mcp_names: Arc<RwLock<HashSet<String>>>,
    result_store: Arc<ToolResultStore>,
}

impl ToolRegistry {
    pub fn new(context: Arc<ToolContext>, builtin: Vec<Arc<dyn Tool>>) -> Self {
        let result_store = Arc::new(ToolResultStore::for_data_dir(&context.data_dir));
        Self {
            context,
            builtin,
            mcp_tools: Arc::new(RwLock::new(Vec::new())),
            loaded_mcp_names: Arc::new(RwLock::new(HashSet::new())),
            result_store,
        }
    }

    pub fn result_store(&self) -> &ToolResultStore {
        self.result_store.as_ref()
    }

    pub fn set_mcp_tools(&self, tools: Vec<Arc<DynamicTool>>) {
        let mut guard = self.mcp_tools.write().expect("mcp tools lock poisoned");
        *guard = tools;
    }

    pub fn builtin_ids(&self) -> Vec<&'static str> {
        self.builtin.iter().map(|t| t.id()).collect()
    }

    pub fn is_tool_enabled(&self, id: &str) -> bool {
        self.context.settings.is_tool_enabled(id, true)
    }

    pub fn load_mcp_tools(&self, names: &[String]) -> usize {
        let mut loaded = self.loaded_mcp_names.write().expect("loaded mcp lock poisoned");
        let before = loaded.len();
        for name in names {
            loaded.insert(name.clone());
        }
        loaded.len() - before
    }

    pub fn catalog_sections(&self) -> (Option<String>, Option<String>) {
        let tools = self.mcp_tools.read().expect("mcp tools lock poisoned");
        if tools.is_empty() {
            return (None, None);
        }
        let loaded = self.loaded_mcp_names.read().expect("loaded mcp lock poisoned");
        let mut unloaded_lines = Vec::new();
        let mut loaded_names = Vec::new();
        for t in tools.iter() {
            if loaded.contains(&t.id) || tools.len() <= 8 {
                loaded_names.push(t.id.clone());
            } else {
                unloaded_lines.push(format!("- `{}`: {}", t.id, t.schema.description));
            }
        }
        let cat = if unloaded_lines.is_empty() {
            None
        } else {
            Some(format!(
                "## Tool Catalog (not loaded yet)\nCall `load_tools` with `names` to load any of these MCP tools:\n{}",
                unloaded_lines.join("\n")
            ))
        };
        let lsec = if loaded_names.is_empty() {
            None
        } else {
            Some(format!("## Loaded Tools\n{}", loaded_names.join(", ")))
        };
        (cat, lsec)
    }

    pub async fn invoke_by_name(&self, name: &str, args: Value) -> ToolExecutionOutput {
        let call_id = uuid::Uuid::new_v4().to_string();
        self.invoke_by_name_with_id(&call_id, name, args).await
    }

    pub async fn invoke_by_name_with_id(
        &self,
        call_id: &str,
        name: &str,
        args: Value,
    ) -> ToolExecutionOutput {
        let start = Instant::now();
        let resolved_name = resolve_tool_alias(name);

        if resolved_name == "find_tools" {
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let mcp = self.mcp_tools.read().expect("mcp tools lock poisoned");
            let loaded = self
                .loaded_mcp_names
                .read()
                .expect("loaded mcp lock poisoned");
            let mut matches: Vec<Value> = mcp
                .iter()
                .filter(|t| {
                    query.is_empty()
                        || t.id.to_ascii_lowercase().contains(&query)
                        || t.server_name.to_ascii_lowercase().contains(&query)
                        || t.schema.description.to_ascii_lowercase().contains(&query)
                })
                .map(|t| {
                    json!({
                        "name": t.id,
                        "server": t.server_name,
                        "description": t.schema.description,
                        "loaded": loaded.contains(&t.id) || mcp.len() <= 8,
                    })
                })
                .collect();
            for b in &self.builtin {
                let schema = b.schema();
                if !query.is_empty()
                    && (b.id().to_ascii_lowercase().contains(&query)
                        || schema.description.to_ascii_lowercase().contains(&query))
                {
                    matches.push(json!({
                        "name": b.id(),
                        "server": "builtin",
                        "description": schema.description,
                        "loaded": self.is_tool_enabled(b.id()),
                    }));
                }
            }
            return ToolExecutionOutput {
                tool_call_id: call_id.to_string(),
                tool_name: name.to_string(),
                content: json!({
                    "success": true,
                    "count": matches.len(),
                    "matches": matches,
                    "hint": "Call load_tools with names to load any unloaded MCP tools.",
                })
                .to_string(),
                succeeded: true,
                duration_ms: start.elapsed().as_millis() as i64,
            };
        }

        if resolved_name == "load_tools" {
            let names: Vec<String> = args
                .get("names")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let count = self.load_mcp_tools(&names);
            return ToolExecutionOutput {
                tool_call_id: call_id.to_string(),
                tool_name: name.to_string(),
                content: json!({ "success": true, "newly_loaded": count, "requested": names }).to_string(),
                succeeded: true,
                duration_ms: start.elapsed().as_millis() as i64,
            };
        }

        if let Some(tool) = self.builtin.iter().find(|t| t.id() == resolved_name) {
            if !self.is_tool_enabled(resolved_name) {
                return ToolExecutionOutput {
                    tool_call_id: call_id.to_string(),
                    tool_name: name.to_string(),
                    content: json!({ "success": false, "error": format!("Tool '{name}' is disabled in Settings.") }).to_string(),
                    succeeded: false,
                    duration_ms: 0,
                };
            }
            if let ToolPolicyDecision::Deny(reason) = ToolPolicy::evaluate_builtin(
                resolved_name,
                tool.effect(),
                &self.context.settings,
                self.context.unattended,
            ) {
                self.record_trust(resolved_name, false);
                return ToolExecutionOutput {
                    tool_call_id: call_id.to_string(),
                    tool_name: name.to_string(),
                    content: json!({
                        "success": false,
                        "policy_denied": true,
                        "error": reason,
                    })
                    .to_string(),
                    succeeded: false,
                    duration_ms: 0,
                };
            }
            let out_val = tool.execute(args, &self.context).await;
            let raw_content = match &out_val {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let content = if resolved_name == "read_result" {
                raw_content
            } else {
                self.result_store.truncate_for_model(
                    call_id,
                    Some(resolved_name),
                    &raw_content,
                    TOOL_RESULT_SPILL_THRESHOLD_CHARS,
                )
            };
            let succeeded = out_val.get("success").and_then(|v| v.as_bool()).unwrap_or_else(|| {
                !content.starts_with("Error:") && !content.starts_with("User declined")
            });
            self.record_trust(resolved_name, succeeded);
            return ToolExecutionOutput {
                tool_call_id: call_id.to_string(),
                tool_name: name.to_string(),
                content,
                succeeded,
                duration_ms: start.elapsed().as_millis() as i64,
            };
        }

        let dyn_tool = {
            let guard = self.mcp_tools.read().expect("mcp tools lock poisoned");
            guard.iter().find(|t| t.id == resolved_name).cloned()
        };

        if let Some(mcp) = dyn_tool {
            if let ToolPolicyDecision::Deny(reason) = ToolPolicy::evaluate_mcp(
                &mcp,
                &self.context.settings,
                self.context.unattended,
            ) {
                self.record_trust(resolved_name, false);
                return ToolExecutionOutput {
                    tool_call_id: call_id.to_string(),
                    tool_name: name.to_string(),
                    content: json!({
                        "success": false,
                        "policy_denied": true,
                        "error": reason,
                    })
                    .to_string(),
                    succeeded: false,
                    duration_ms: 0,
                };
            }
            if mcp.require_confirmation
                && let Some(gates) = &self.context.gates
                && !gates
                    .action
                    .confirm_action(
                        crate::gates::DestructiveActionType::McpWrite,
                        format!("Run MCP tool: {}", mcp.id),
                        mcp.server_name.clone(),
                        vec![("Arguments".into(), args.to_string())],
                        mcp.id.clone(),
                        self.context.conversation_id.clone(),
                    )
                    .await
            {
                return ToolExecutionOutput {
                    tool_call_id: call_id.to_string(),
                    tool_name: name.to_string(),
                    content: json!({ "success": false, "error": "User declined MCP tool execution." }).to_string(),
                    succeeded: false,
                    duration_ms: start.elapsed().as_millis() as i64,
                };
            }
            let val = (mcp.runner)(args).await;
            let raw_content = match &val {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let content = self.result_store.truncate_for_model(
                call_id,
                Some(&mcp.id),
                &raw_content,
                TOOL_RESULT_SPILL_THRESHOLD_CHARS,
            );
            let succeeded = !val.get("isError").and_then(|v| v.as_bool()).unwrap_or(false)
                && val.get("success").and_then(|v| v.as_bool()).unwrap_or(true);
            self.record_trust(resolved_name, succeeded);
            return ToolExecutionOutput {
                tool_call_id: call_id.to_string(),
                tool_name: name.to_string(),
                content,
                succeeded,
                duration_ms: start.elapsed().as_millis() as i64,
            };
        }

        ToolExecutionOutput {
            tool_call_id: call_id.to_string(),
            tool_name: name.to_string(),
            content: json!({ "success": false, "error": format!("Unknown tool: {name}") }).to_string(),
            succeeded: false,
            duration_ms: 0,
        }
    }

    fn record_trust(&self, tool_name: &str, succeeded: bool) {
        self.context.trust_ledger.append(TrustLedgerEntry {
            id: uuid::Uuid::new_v4().to_string(),
            timestamp_epoch_ms: chrono::Utc::now().timestamp_millis(),
            event_type: "tool_execution".to_string(),
            family: "tool".to_string(),
            trigger: if self.context.unattended { "unattended" } else { "interactive" }.to_string(),
            actor: "agent".to_string(),
            authority: "user".to_string(),
            outcome: if succeeded { "ok".into() } else { "error".into() },
            label: tool_name.to_string(),
            run_id: self.context.conversation_id.clone(),
            detail: Some(format!("{tool_name} ({})", if succeeded { "ok" } else { "error" })),
        });
    }
}

impl ToolExecutor for ToolRegistry {
    fn tool_schemas(&self) -> Vec<ToolSchema> {
        let mut schemas: Vec<ToolSchema> = self
            .builtin
            .iter()
            .filter(|t| {
                self.is_tool_enabled(t.id())
                    && ToolPolicy::evaluate_builtin(
                        t.id(),
                        t.effect(),
                        &self.context.settings,
                        self.context.unattended,
                    )
                    .is_allowed()
            })
            .map(|t| t.schema())
            .collect();

        let mcp = self.mcp_tools.read().expect("mcp tools lock poisoned");
        let allowed_mcp: Vec<&Arc<DynamicTool>> = mcp
            .iter()
            .filter(|t| {
                ToolPolicy::evaluate_mcp(t, &self.context.settings, self.context.unattended)
                    .is_allowed()
            })
            .collect();
        let loaded = self.loaded_mcp_names.read().expect("loaded mcp lock poisoned");
        if allowed_mcp.len() > 8 {
            schemas.push(ToolSchema {
                name: "find_tools".into(),
                description: "Search available MCP and built-in tools by keyword to discover deferred tool names before loading them.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Optional search keyword" }
                    }
                }),
            });
            schemas.push(ToolSchema {
                name: "load_tools".into(),
                description: "Load deferred MCP tools from the ## Tool Catalog section so their full schemas become available.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "names": { "type": "array", "items": { "type": "string" } }
                    },
                    "required": ["names"]
                }),
            });
            for t in allowed_mcp {
                if loaded.contains(&t.id) {
                    schemas.push(t.schema.clone());
                }
            }
        } else {
            if !allowed_mcp.is_empty() {
                schemas.push(ToolSchema {
                    name: "find_tools".into(),
                    description: "Search available MCP and built-in tools by keyword.".into(),
                    parameters: json!({
                        "type": "object",
                        "properties": {
                            "query": { "type": "string", "description": "Optional search keyword" }
                        }
                    }),
                });
            }
            for t in allowed_mcp {
                schemas.push(t.schema.clone());
            }
        }
        schemas
    }

    fn is_write_tool(&self, name: &str) -> bool {
        let resolved = resolve_tool_alias(name);
        if let Some(t) = self.builtin.iter().find(|t| t.id() == resolved) {
            return t.effect() == ToolEffect::World;
        }
        let mcp = self.mcp_tools.read().expect("mcp tools lock poisoned");
        mcp.iter()
            .find(|t| t.id == resolved)
            .is_some_and(|t| t.require_confirmation)
    }

    fn execute_tool<'a>(
        &'a self,
        call: &'a ToolCallRecord,
    ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>> {
        Box::pin(async move {
            let args = serde_json::from_str::<Value>(&call.arguments).unwrap_or_else(|_| json!({}));
            self.invoke_by_name_with_id(&call.id, &call.name, args).await
        })
    }
}

/// Resolves Kotlin/legacy compatibility tool aliases to canonical Rust tool IDs.
pub fn resolve_tool_alias(name: &str) -> &str {
    match name {
        "get_local_time" => "get_current_time",
        "fetch_url" => "web_fetch",
        other => other,
    }
}
