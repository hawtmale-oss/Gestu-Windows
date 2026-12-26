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

use crate::gates::{ConsentGates, read_recover, write_recover};
use crate::tool_results::ToolResultStore;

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

/// Canonical tool IDs that create, mutate, log, reinforce, forget, or promote memories.
pub fn is_memory_write_tool(canonical: &str) -> bool {
    matches!(
        canonical,
        "memory_store"
            | "memory_learn"
            | "memory_log"
            | "memory_reinforce"
            | "memory_forget"
            | "promote_learning"
            | "update_soul"
    )
}

impl ToolPolicy {
    /// Personal stores are independent of device accounts and opt in per tool.
    pub fn personal_source(id: &str) -> Option<&'static str> {
        match id {
            "search_calendar_events" | "create_calendar_event" | "delete_calendar_event" => {
                Some("search_calendar_events")
            }
            "search_contacts" | "create_contact" | "delete_contact" => Some("search_contacts"),
            _ => None,
        }
    }

    pub fn attended_only(id: &str) -> bool {
        Self::personal_source(id).is_some()
            || matches!(
                id,
                "delete_email" | "reply_email" | "move_email" | "mark_email_read" | "fs_copy"
            )
    }

    pub fn is_commitment_write(canonical: &str) -> bool {
        matches!(
            canonical,
            "create_commitment" | "complete_commitment" | "cancel_commitment"
        )
    }

    // Notification-only reminders inherit the corresponding task control.
    // Listing stays available when scheduling is paused.
    fn commitment_control(canonical: &str) -> Option<&'static str> {
        match canonical {
            "create_commitment" => Some("schedule_task"),
            "complete_commitment" | "cancel_commitment" => Some("cancel_task"),
            "list_commitments" => Some("list_tasks"),
            _ => None,
        }
    }

    /// Built-in tools that can start or control a shell process.
    pub fn is_shell(canonical: &str) -> bool {
        matches!(canonical, "execute_shell_command" | "bg_start" | "bg_stop")
    }

    pub fn blocked_background_shell(canonical: &str, settings: &AppSettings) -> bool {
        Self::is_shell(canonical) && !settings.unattended_shell_enabled()
    }

    /// Evaluates whether a built-in tool call may execute under the full [`ToolContext`].
    ///
    /// Approved subagent runs (`ctx.subagent_mode.is_some()`) are governed by their outer
    /// [`crate::dispatch::ScopedExecutor`] (`DispatchScope`: `depth >= 1`, `preset`, `allow_shell`,
    /// `allow_browser`), so this method allows subagent-scoped tools through instead of blindly
    /// stripping write/shell/browser tools in Standard mode — except when the user has toggled off
    /// memory creation. Reminder checks also apply before the subagent exemption.
    pub fn evaluate_builtin_for_context(
        tool_id: &str,
        effect: ToolEffect,
        ctx: &ToolContext,
    ) -> ToolPolicyDecision {
        let canonical = resolve_tool_alias(tool_id);
        if is_memory_write_tool(canonical) && !ctx.settings.is_memory_writes_enabled() {
            return ToolPolicyDecision::Deny(format!(
                "Blocked: making new memories is currently turned off by the user ('{canonical}' is disabled)."
            ));
        }
        if matches!(
            canonical,
            "web_search"
                | "web_fetch"
                | "setup_email"
                | "list_email_accounts"
                | "list_email_folders"
                | "check_email"
                | "get_email_status"
                | "list_emails"
                | "read_email"
                | "search_emails"
                | "send_email"
                | "delete_email"
                | "move_email"
                | "mark_email_read"
                | "reply_email"
        ) && ctx.settings.total_privacy_mode()
        {
            return ToolPolicyDecision::Deny("Blocked by Total Privacy Mode.".into());
        }
        // A narrower read cannot revive a disabled data source, even in a child scope.
        let source = match canonical {
            "list_email_folders" | "check_email" | "get_email_status" => Some("list_emails"),
            "reply_email" => Some("send_email"),
            "move_email" => Some("delete_email"),
            "mark_email_read" => Some("read_email"),
            "fs_stat" => Some("fs_list"),
            "fs_copy" => Some("fs_write"),
            "get_battery_status" => Some("get_device_state"),
            _ => None,
        };
        if source.is_some_and(|id| !ctx.settings.is_tool_enabled(id, true)) {
            return ToolPolicyDecision::Deny("This data source is disabled in Settings.".into());
        }
        if canonical == "fs_copy" && !ctx.settings.is_tool_enabled("fs_read", true) {
            return ToolPolicyDecision::Deny("Reading files is disabled.".into());
        }
        if Self::attended_only(canonical) {
            if ctx.unattended
                || ctx.subagent_mode.is_some()
                || (effect == ToolEffect::World && ctx.gates.is_none())
            {
                return ToolPolicyDecision::Deny(
                    "This tool requires a direct, interactive request.".into(),
                );
            }
            if let Some(parent) = Self::personal_source(canonical)
                && (!ctx.settings.is_tool_enabled(parent, false)
                    || !ctx.settings.is_tool_enabled(canonical, false))
            {
                return ToolPolicyDecision::Deny(
                    "Enable the local collection and tool in Settings → Tools.".into(),
                );
            }
        }
        if Self::commitment_control(canonical).is_some() {
            if Self::is_commitment_write(canonical) && ctx.gates.is_none() {
                return ToolPolicyDecision::Deny(
                    "Reminder changes require interactive confirmation.".into(),
                );
            }
            return Self::evaluate_builtin(canonical, effect, &ctx.settings, ctx.unattended);
        }
        // User-approved workers use the dispatch scope. Scheduler-launched
        // workers also carry the parent's outer unattended policy.
        if ctx.subagent_mode.is_some() {
            return ToolPolicyDecision::Allow;
        }
        Self::evaluate_builtin(tool_id, effect, &ctx.settings, ctx.unattended)
    }

    /// Evaluates whether a built-in tool call may execute under the current attended/unattended
    /// context and settings.
    pub fn evaluate_builtin(
        tool_id: &str,
        effect: ToolEffect,
        settings: &AppSettings,
        unattended: bool,
    ) -> ToolPolicyDecision {
        let canonical = resolve_tool_alias(tool_id);
        if is_memory_write_tool(canonical) && !settings.is_memory_writes_enabled() {
            return ToolPolicyDecision::Deny(format!(
                "Blocked: making new memories is currently turned off by the user ('{canonical}' is disabled)."
            ));
        }

        if let Some(related) = Self::commitment_control(canonical) {
            if unattended && Self::is_commitment_write(canonical) {
                return ToolPolicyDecision::Deny(
                    "Reminder changes are blocked during unattended runs.".into(),
                );
            }
            if !settings.is_commitments_enabled()
                || !settings.is_tool_enabled(canonical, true)
                || !settings.is_tool_enabled(related, true)
                || (Self::is_commitment_write(canonical) && !settings.is_scheduling_enabled())
            {
                return ToolPolicyDecision::Deny(
                    "Reminders are disabled by the current settings.".into(),
                );
            }
        }
        if !unattended {
            return ToolPolicyDecision::Allow;
        }

        if Self::blocked_background_shell(canonical, settings) {
            return ToolPolicyDecision::Deny("Blocked by unattended ToolPolicy. Background PowerShell requires explicit unattended shell access in Settings → Tools.".into());
        }

        // Desktop GUI control, screen automation, and built-in WebView2 browser automation always
        // require interactive presence unless full_access_mode is explicitly enabled.
        if canonical.starts_with("desktop_") || canonical.starts_with("browser_") {
            if crate::gates::is_effective_full_access(settings) {
                return ToolPolicyDecision::Allow;
            }
            return ToolPolicyDecision::Deny(format!(
                "Blocked by unattended ToolPolicy: interactive GUI/browser tool '{canonical}' requires interactive approval (or full_access_mode)."
            ));
        }

        if Self::attended_only(canonical) {
            return ToolPolicyDecision::Deny("This tool needs an attended request.".into());
        }
        // External email send / account mutation require explicit full_access_mode when unattended.
        if matches!(canonical, "send_email" | "setup_email") {
            if crate::gates::is_effective_full_access(settings) {
                return ToolPolicyDecision::Allow;
            }
            return ToolPolicyDecision::Deny(format!(
                "Blocked by unattended ToolPolicy: email mutation tool '{canonical}' requires interactive approval (or full_access_mode)."
            ));
        }

        // Only ordinary agent jobs and notifications are safe here.
        if matches!(canonical, "send_notification" | "schedule_task") {
            return ToolPolicyDecision::Allow;
        }

        // The background shell grant covers only shell tools.
        let is_destructive = effect == ToolEffect::World || canonical == "memory_forget";
        if is_destructive {
            if crate::gates::is_effective_full_access(settings) || Self::is_shell(canonical) {
                return ToolPolicyDecision::Allow;
            }
            return ToolPolicyDecision::Deny(format!(
                "Blocked by unattended ToolPolicy: '{canonical}' is a destructive/world tool and requires full_access_mode."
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
        if !settings.is_tool_enabled(&tool.id, true) || !tool.server_allowed(settings) {
            return ToolPolicyDecision::Deny(
                "MCP tool is unavailable under current settings.".into(),
            );
        }
        if !unattended || !tool.needs_write_confirmation() {
            return ToolPolicyDecision::Allow;
        }
        if crate::gates::is_effective_full_access(settings) {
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
    /// Set to `Some("readonly" | "shell" | "worktree")` inside a subagent run so
    /// `ToolPolicy` defers to the subagent's `DispatchScope` and `powershell` enforces
    /// `SandboxMode::ReadOnly` for read-only subagents.
    pub subagent_mode: Option<String>,
    /// Optional isolated built-in browser profile id (`"default"`, `"work"`, `"sub-a1b2c3d4"`).
    /// Subagents automatically receive a dedicated profile so they never collide with the
    /// user's active browser tab or cookies.
    pub browser_profile: Option<String>,
}

impl ToolContext {
    /// Re-evaluate live toggles and policy after awaiting an approval.
    pub(crate) fn still_allowed(&self, tool: &dyn Tool) -> bool {
        self.settings.is_tool_enabled(tool.id(), true)
            && ToolPolicy::evaluate_builtin_for_context(tool.id(), tool.effect(), self).is_allowed()
    }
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

#[derive(Clone, Debug, Eq, PartialEq, Hash, serde::Serialize, serde::Deserialize)]
pub struct McpRegistration {
    id: String,
    stdio: bool,
}

impl From<&gestu_storage::models::McpServerConfig> for McpRegistration {
    fn from(cfg: &gestu_storage::models::McpServerConfig) -> Self {
        Self {
            id: cfg.id.clone(),
            stdio: cfg.is_stdio(),
        }
    }
}

pub struct DynamicTool {
    /// Present for MCP manager registrations, so removal or privacy changes
    /// take effect even before the next server refresh.
    pub server: Option<McpRegistration>,
    pub id: String,
    pub server_name: String,
    pub require_confirmation: bool,
    pub read_only_hint: bool,
    pub destructive_hint: bool,
    pub schema: ToolSchema,
    pub runner: ToolRunner,
}

impl DynamicTool {
    pub fn needs_write_confirmation(&self) -> bool {
        self.require_confirmation && !(self.read_only_hint && !self.destructive_hint)
    }

    fn server_allowed(&self, settings: &AppSettings) -> bool {
        let Some(server) = &self.server else {
            // Unmanaged registrations have no proof of a local-only transport.
            return !settings.total_privacy_mode();
        };
        !gestu_llm::pro::is_feature_locked_now(gestu_llm::pro::ProFeature::McpServers, settings)
            && settings.mcp_servers().iter().any(|cfg| {
                cfg.id == server.id
                    && cfg.is_stdio() == server.stdio
                    && cfg.name == self.server_name
                    && cfg.is_enabled
                    && cfg.require_write_confirmation == self.require_confirmation
                    && (!settings.total_privacy_mode() || cfg.is_stdio())
            })
    }
}

pub struct ToolRegistry {
    pub context: Arc<ToolContext>,
    builtin: Vec<Arc<dyn Tool>>,
    mcp_tools: Arc<RwLock<Vec<Arc<DynamicTool>>>>,
    loaded_mcp_names: Arc<RwLock<HashSet<String>>>,
    local_sticky_tools: Arc<RwLock<LocalStickyToolRegistry>>,
    result_store: Arc<ToolResultStore>,
    file_observations: Arc<crate::harness::FileObservationTracker>,
    taint_state: Arc<crate::injection::TurnTaintState>,
}

impl ToolRegistry {
    pub fn new(context: Arc<ToolContext>, builtin: Vec<Arc<dyn Tool>>) -> Self {
        let result_store = Arc::new(ToolResultStore::new(
            &context.data_dir,
            context.conversation_id.as_deref(),
        ));
        let file_observations = Arc::new(crate::harness::FileObservationTracker::new());
        let builtin = crate::scoped_fs::reroot_scoped_fs_tools_with_observations(
            &builtin,
            None,
            Some(Arc::clone(&file_observations)),
        );
        Self {
            context,
            builtin,
            mcp_tools: Arc::new(RwLock::new(Vec::new())),
            loaded_mcp_names: Arc::new(RwLock::new(HashSet::new())),
            local_sticky_tools: Arc::new(RwLock::new(LocalStickyToolRegistry::new())),
            result_store,
            file_observations,
            taint_state: Arc::new(crate::injection::TurnTaintState::new()),
        }
    }

    /// Reuse the registered tools and MCP servers. Resolve spills against the
    /// replacement context so a new chat never inherits the parent's handles.
    ///
    /// One deliberate exception: the scoped-fs tools are re-instantiated as thin
    /// root-bound wrappers confined to `ctx.workspace_dir` (see
    /// `crate::scoped_fs::reroot_scoped_fs_tools`). They are stateless apart from that
    /// resolver slot, so this is a cheap rewrap of 8 Arcs — every other builtin `Arc`
    /// is shared identical. Without it, fs tools would keep resolving relative paths
    /// against `settings.shared_folders()` while the shell tool runs in
    /// `ctx.workspace_dir` (the three-roots inconsistency): prompt, shell cwd, and fs
    /// roots then all agree on the per-dispatch root. The resolver cannot live on
    /// `ToolContext` instead because adding a field there would break struct literals
    /// in files outside this change's ownership.
    pub fn with_context(&self, ctx: ToolContext) -> ToolRegistry {
        let file_observations = Arc::new(crate::harness::FileObservationTracker::new());
        let builtin = crate::scoped_fs::reroot_scoped_fs_tools_with_observations(
            &self.builtin,
            Some(&ctx.workspace_dir),
            Some(Arc::clone(&file_observations)),
        );
        ToolRegistry {
            result_store: Arc::new(ToolResultStore::new(
                &ctx.data_dir,
                ctx.conversation_id.as_deref(),
            )),
            context: Arc::new(ctx),
            builtin,
            mcp_tools: Arc::clone(&self.mcp_tools),
            loaded_mcp_names: Arc::new(RwLock::new(HashSet::new())),
            local_sticky_tools: Arc::clone(&self.local_sticky_tools),
            file_observations,
            taint_state: Arc::new(crate::injection::TurnTaintState::new()),
        }
    }

    /// Like [`Self::with_context`], but keeps the parent's `settings.shared_folders()` resolver
    /// for scoped-fs tools (used by normal-Chat `readonly`/`shell` subagents when no isolated
    /// worktree/project root was requested, so they can inspect the user's configured shared folders).
    pub fn with_context_keeping_shared_folders(&self, ctx: ToolContext) -> ToolRegistry {
        let file_observations = Arc::new(crate::harness::FileObservationTracker::new());
        let builtin = crate::scoped_fs::reroot_scoped_fs_tools_with_observations(
            &self.builtin,
            None,
            Some(Arc::clone(&file_observations)),
        );
        ToolRegistry {
            result_store: Arc::new(ToolResultStore::new(
                &ctx.data_dir,
                ctx.conversation_id.as_deref(),
            )),
            context: Arc::new(ctx),
            builtin,
            mcp_tools: Arc::clone(&self.mcp_tools),
            loaded_mcp_names: Arc::new(RwLock::new(HashSet::new())),
            local_sticky_tools: Arc::clone(&self.local_sticky_tools),
            file_observations,
            taint_state: Arc::new(crate::injection::TurnTaintState::new()),
        }
    }

    pub fn taint_state(&self) -> &Arc<crate::injection::TurnTaintState> {
        &self.taint_state
    }

    pub fn file_observations(&self) -> &Arc<crate::harness::FileObservationTracker> {
        &self.file_observations
    }

    pub fn result_store(&self) -> &ToolResultStore {
        self.result_store.as_ref()
    }

    pub fn set_mcp_tools(&self, tools: Vec<Arc<DynamicTool>>) {
        let mut guard = write_recover(&self.mcp_tools);
        *guard = tools;
    }

    pub fn builtin_ids(&self) -> Vec<&'static str> {
        self.builtin.iter().map(|t| t.id()).collect()
    }

    pub fn builtin_effect(&self, id: &str) -> Option<ToolEffect> {
        self.builtin
            .iter()
            .find(|t| t.id() == id)
            .map(|t| t.effect())
    }

    pub fn is_tool_enabled(&self, id: &str) -> bool {
        self.context
            .settings
            .is_tool_enabled(id, ToolPolicy::personal_source(id).is_none())
    }

    fn can_page(&self) -> bool {
        self.builtin
            .iter()
            .any(|t| t.id() == "read_result" && self.builtin_visible(t.as_ref()))
    }

    fn builtin_visible(&self, tool: &dyn Tool) -> bool {
        let id = tool.id();
        (id != "read_result"
            || self
                .context
                .conversation_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()))
            && self.is_tool_enabled(id)
            && crate::dispatch::visible(id, tool.effect())
            && ToolPolicy::evaluate_builtin_for_context(id, tool.effect(), &self.context)
                .is_allowed()
    }

    fn mcp_visible(&self, t: &DynamicTool) -> bool {
        let effect = if t.require_confirmation {
            ToolEffect::World
        } else {
            ToolEffect::ReadOnly
        };
        t.id.len() <= 128
            && crate::dispatch::visible(&t.id, effect)
            && ToolPolicy::evaluate_mcp(t, &self.context.settings, self.context.unattended)
                .is_allowed()
    }

    fn readable_origins(&self) -> HashSet<crate::tool_results::Origin> {
        use crate::tool_results::Origin;
        let mut origins: HashSet<_> = self
            .builtin
            .iter()
            .filter(|t| t.id() != "read_result" && self.builtin_visible(t.as_ref()))
            .map(|t| Origin::Builtin(t.id().into()))
            .collect();
        origins.extend(
            read_recover(&self.mcp_tools)
                .iter()
                .filter(|t| self.mcp_visible(t))
                .map(|t| Origin::mcp(t)),
        );
        origins
    }

    fn discovery(&self, helper: &str, args: &Value) -> Value {
        let local = gestu_llm::engine::TOOL_REQUEST
            .try_with(|r| r.0)
            .unwrap_or(true);
        let tools = read_recover(&self.mcp_tools);
        let mcp: Vec<_> = tools.iter().filter(|t| self.mcp_visible(t)).collect();
        let defer_mcp = local || mcp.len() > 8;
        if helper == "load_tools" {
            let Some(names) = args["names"].as_array().filter(|a| {
                (1..=8).contains(&a.len())
                    && a.iter().all(|v| {
                        v.as_str().is_some_and(|s| {
                            (1..=128).contains(&s.len())
                                && !s.trim().is_empty()
                                && !s.contains(char::is_control)
                        })
                    })
            }) else {
                return json!({"success":false, "error":"Pass 1 to 8 valid tool names."});
            };
            let mut loaded = write_recover(&self.loaded_mcp_names);
            let mut unavailable = json!({});
            let mut count = 0;
            let mut accepted = 0;
            for name in names.iter().filter_map(Value::as_str) {
                let id = resolve_tool_alias(name.trim());
                let (deferred, track_loaded) =
                    if let Some(t) = self.builtin.iter().find(|t| t.id() == id) {
                        if !self.builtin_visible(t.as_ref()) {
                            unavailable[name] = if self.is_tool_enabled(id) {
                                "policy_denied"
                            } else {
                                "disabled"
                            }
                            .into();
                            continue;
                        }
                        let local_deferred = local && !LOCAL_CORE_BUILTIN_TOOLS.contains(&id);
                        let profile_deferred = !is_desktop_harness_core_builtin(id);
                        (local_deferred, local_deferred || profile_deferred)
                    } else if mcp.iter().any(|t| t.id == id) {
                        (defer_mcp, defer_mcp)
                    } else {
                        // A denied private server must be indistinguishable from an absent one.
                        unavailable[name] = "unsupported".into();
                        continue;
                    };
                accepted += 1;
                if track_loaded {
                    let inserted = loaded.insert(id.to_owned());
                    if deferred && inserted {
                        count += 1;
                    }
                }
            }
            let mut result = json!({"success":accepted > 0, "newly_loaded":count,
                "requested":names, "unavailable":unavailable});
            if accepted == 0 {
                result["error"] = "No requested tools are available.".into();
            }
            return result;
        }

        if !args.is_object()
            || args.get("query").is_some_and(|q| !q.is_string())
            || args.get("offset").is_some_and(|o| !o.is_u64())
            || args
                .get("limit")
                .is_some_and(|n| !matches!(n.as_u64(), Some(1..=8)))
        {
            return json!({"success":false, "error":"Use a text query, nonnegative offset and limit of 1 to 8."});
        }
        let query = args["query"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let query = resolve_tool_alias(&query);
        let offset = args["offset"].as_u64().unwrap_or(0) as usize;
        let limit = args["limit"].as_u64().unwrap_or(8) as usize;
        let loaded = read_recover(&self.loaded_mcp_names);
        let mut matches = Vec::new();
        let mut room = crate::tool_results::model_limit("find_tools").saturating_sub(300);
        let mut total = 0;
        let mut add = |id: &str, server: &str, description: &str, eager: bool| {
            if !query.is_empty()
                && ![id, server, description]
                    .iter()
                    .any(|s| s.to_ascii_lowercase().contains(query))
            {
                return;
            }
            if total >= offset && matches.len() < limit {
                let item = json!({
                    "name": id, "server": compact_catalog_summary(server, 48),
                    "description": compact_catalog_summary(description, 100),
                    "loaded": eager || loaded.contains(id),
                });
                let size = item.to_string().chars().count() + 1;
                if size <= room {
                    matches.push(item);
                    room -= size;
                } else {
                    room = 0;
                }
            }
            total += 1;
        };
        for t in mcp {
            add(&t.id, &t.server_name, &t.schema.description, !defer_mcp);
        }
        for t in self
            .builtin
            .iter()
            .filter(|t| self.builtin_visible(t.as_ref()))
        {
            add(
                t.id(),
                "builtin",
                &t.schema().description,
                !local || LOCAL_CORE_BUILTIN_TOOLS.contains(&t.id()),
            );
        }
        let end = offset.saturating_add(matches.len());
        json!({"success":true, "count":matches.len(), "total":total, "matches":matches,
            "next_offset":(end < total).then_some(end), "truncated":end < total,
            "hint":"Use load_tools with names to request deferred schemas. Permissions still apply."})
    }

    pub fn catalog_sections(&self) -> (Option<String>, Option<String>) {
        self.catalog_sections_for(false)
    }

    /// Formats deferred and loaded MCP tool catalog sections for the system prompt.
    ///
    /// Unloaded MCP descriptions are trimmed to a single compact line (and grouped by server name
    /// on local models) so verbose multi-paragraph MCP server docs never blow local `n_ctx`.
    pub fn catalog_sections_for(&self, is_local: bool) -> (Option<String>, Option<String>) {
        let tools = read_recover(&self.mcp_tools);
        let loaded = read_recover(&self.loaded_mcp_names);
        let tools: Vec<_> = tools.iter().filter(|t| self.mcp_visible(t)).collect();
        let defer_all = tools.len() > 8 || is_local;
        let mut unloaded_lines = Vec::new();
        let mut unloaded_by_server: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        let mut loaded_names = Vec::new();
        for t in tools.iter() {
            if loaded.contains(&t.id) || !defer_all {
                loaded_names.push(t.id.clone());
            } else if is_local {
                let server = if t.server_name.trim().is_empty() {
                    "MCP".to_string()
                } else {
                    t.server_name.trim().to_string()
                };
                unloaded_by_server
                    .entry(server)
                    .or_default()
                    .push(format!("`{}`", t.id));
            } else {
                let summary = compact_catalog_summary(&t.schema.description, 120);
                if summary.is_empty() {
                    unloaded_lines.push(format!("- `{}`", t.id));
                } else {
                    unloaded_lines.push(format!("- `{}`: {summary}", t.id));
                }
            }
        }
        if is_local {
            // Surface deferred built-in tools grouped compactly so local models know every
            // available capability (browser, git, background jobs, subagent, Office/Adobe, UIA)
            // without guessing tool names.
            let mut deferred_groups: std::collections::BTreeMap<&'static str, Vec<&'static str>> =
                std::collections::BTreeMap::new();
            for b in &self.builtin {
                let id = b.id();
                if !self.builtin_visible(b.as_ref())
                    || LOCAL_CORE_BUILTIN_TOOLS.contains(&id)
                    || loaded.contains(id)
                {
                    continue;
                }
                let grp = if id.starts_with("browser_") {
                    "Browser"
                } else if id.starts_with("git_") {
                    "Git"
                } else if id.starts_with("bg_") {
                    "Background Jobs"
                } else if id.starts_with("fs_") {
                    "Files"
                } else if id.starts_with("doc_") {
                    "Office & Adobe Docs"
                } else if id.starts_with("desktop_") {
                    "Desktop UI Control"
                } else if id.contains("email") {
                    "Email"
                } else if id.starts_with("lsp_") {
                    "Code Intelligence (LSP)"
                } else if id.starts_with("skill_")
                    || id.starts_with("subagent")
                    || id == "submit_plan"
                {
                    "Agents & Skills"
                } else {
                    "System & Memory"
                };
                deferred_groups.entry(grp).or_default().push(id);
            }
            for (grp, names) in deferred_groups {
                let joined = names
                    .into_iter()
                    .map(|n| format!("`{n}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                unloaded_lines.push(format!("- **{grp}**: {joined}"));
            }
            for (server, names) in unloaded_by_server {
                unloaded_lines.push(format!("- **{server}**: {}", names.join(", ")));
            }
        }
        let cat = if unloaded_lines.is_empty() {
            None
        } else {
            Some(format!(
                "## Tool Catalog (not loaded yet)\nCall `load_tools` with `names` to load any of these tools:\n{}",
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

        if matches!(resolved_name, "find_tools" | "load_tools") {
            let result = self.discovery(resolved_name, &args);
            return ToolExecutionOutput {
                tool_call_id: call_id.to_string(),
                tool_name: name.to_string(),
                succeeded: result["success"] == true,
                content: result.to_string(),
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
            if let ToolPolicyDecision::Deny(reason) = ToolPolicy::evaluate_builtin_for_context(
                resolved_name,
                tool.effect(),
                &self.context,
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
            let layered = crate::permission_rules::LayeredPermissionPolicy::load(
                &self.context.workspace_dir,
                &self.context.data_dir,
            );
            match layered.evaluate(resolved_name, &args) {
                crate::permission_rules::PolicyDecision::Deny(reason) => {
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
                crate::permission_rules::PolicyDecision::Ask(reason) => {
                    let action_type = if resolved_name == "fs_delete" {
                        crate::gates::DestructiveActionType::HostFileDelete
                    } else {
                        crate::gates::DestructiveActionType::Other
                    };
                    let approved = if action_type != crate::gates::DestructiveActionType::HostFileDelete
                        && crate::gates::is_effective_full_access(&self.context.settings)
                    {
                        true
                    } else if !self.context.unattended
                        && let Some(gates) = &self.context.gates
                    {
                        gates
                            .action
                            .confirm_action_mandatory(
                                action_type,
                                format!("Permission rule review: {resolved_name}"),
                                resolved_name.to_string(),
                                vec![("Rule".into(), reason.clone()), ("Arguments".into(), args.to_string())],
                                "",
                                self.context.conversation_id.clone(),
                            )
                            .await
                    } else {
                        false
                    };
                    if !approved {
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
                }
                _ => {}
            }
            if let Some(reason) = self.taint_state.should_escalate_tool(
                resolved_name,
                &args,
                &self.context.workspace_dir,
                false,
            ) {
                let hard_floor_action = match resolved_name {
                    "fs_delete" => Some(crate::gates::DestructiveActionType::HostFileDelete),
                    "send_email" | "reply_email" => {
                        Some(crate::gates::DestructiveActionType::EmailSend)
                    }
                    "delete_email" => Some(crate::gates::DestructiveActionType::EmailDelete),
                    _ => None,
                };
                let approved = if hard_floor_action.is_none()
                    && crate::gates::is_effective_full_access(&self.context.settings)
                {
                    true
                } else if !self.context.unattended
                    && let Some(gates) = &self.context.gates
                {
                    if let Some(action_type) = hard_floor_action {
                        gates
                            .action
                            .confirm_action_hard_floor(
                                action_type,
                                format!("Safety review: {resolved_name}"),
                                resolved_name.to_string(),
                                vec![("Warning".into(), reason.clone()), ("Arguments".into(), args.to_string())],
                                "",
                                self.context.conversation_id.clone(),
                            )
                            .await
                    } else {
                        gates
                            .action
                            .confirm_action(
                                crate::gates::DestructiveActionType::Other,
                                format!("Safety review: {resolved_name}"),
                                resolved_name.to_string(),
                                vec![("Warning".into(), reason.clone()), ("Arguments".into(), args.to_string())],
                                "",
                                self.context.conversation_id.clone(),
                            )
                            .await
                    }
                } else {
                    false
                };
                if !approved {
                    self.taint_state.record_block();
                    self.record_trust(resolved_name, false);
                    return ToolExecutionOutput {
                        tool_call_id: call_id.to_string(),
                        tool_name: name.to_string(),
                        content: json!({
                            "success": false,
                            "injection_guard_blocked": true,
                            "error": reason,
                        })
                        .to_string(),
                        succeeded: false,
                        duration_ms: 0,
                    };
                }
                self.taint_state.record_approval();
            }
            let mut call_args = args;
            let pre_hook = crate::hooks::run_hooks_layered(
                &self.context.workspace_dir,
                Some(&self.context.data_dir),
                !self.context.unattended || self.context.settings.unattended_shell_enabled(),
                self.context.settings.total_privacy_mode(),
                crate::hooks::HookEvent::PreToolUse,
                resolved_name,
                &json!({ "tool": resolved_name, "arguments": call_args }),
            )
            .await;
            match pre_hook {
                crate::hooks::HookOutcome::Block { reason } => {
                    self.record_trust(resolved_name, false);
                    return ToolExecutionOutput {
                        tool_call_id: call_id.to_string(),
                        tool_name: name.to_string(),
                        content: json!({
                            "success": false,
                            "hook_blocked": true,
                            "error": reason,
                        })
                        .to_string(),
                        succeeded: false,
                        duration_ms: start.elapsed().as_millis() as i64,
                    };
                }
                crate::hooks::HookOutcome::Ask {
                    reason,
                    updated_input,
                } => {
                    if let Some(ui) = updated_input {
                        call_args = ui;
                    }
                    let action_type = if resolved_name == "fs_delete" {
                        crate::gates::DestructiveActionType::HostFileDelete
                    } else {
                        crate::gates::DestructiveActionType::Other
                    };
                    let approved = if action_type != crate::gates::DestructiveActionType::HostFileDelete
                        && crate::gates::is_effective_full_access(&self.context.settings)
                    {
                        true
                    } else if !self.context.unattended
                        && let Some(gates) = &self.context.gates
                    {
                        gates
                            .action
                            .confirm_action_mandatory(
                                action_type,
                                format!("Hook review: {resolved_name}"),
                                resolved_name.to_string(),
                                vec![
                                    ("Reason".into(), reason.clone()),
                                    ("Arguments".into(), call_args.to_string()),
                                ],
                                "",
                                self.context.conversation_id.clone(),
                            )
                            .await
                    } else {
                        false
                    };
                    if !approved {
                        self.record_trust(resolved_name, false);
                        return ToolExecutionOutput {
                            tool_call_id: call_id.to_string(),
                            tool_name: name.to_string(),
                            content: json!({
                                "success": false,
                                "hook_blocked": true,
                                "error": reason,
                            })
                            .to_string(),
                            succeeded: false,
                            duration_ms: start.elapsed().as_millis() as i64,
                        };
                    }
                }
                crate::hooks::HookOutcome::Allow { updated_input, .. } => {
                    if let Some(ui) = updated_input {
                        call_args = ui;
                    }
                }
            }
            let job = tool.execute(call_args.clone(), &self.context);
            let reading = matches!(
                resolved_name,
                "desktop_observe"
                    | "desktop_screenshot"
                    | "desktop_ui_tree"
                    | "desktop_active_window"
                    | "desktop_list_apps"
                    | "desktop_list_windows"
                    | "desktop_clipboard_read"
                    | "browser_snapshot"
                    | "browser_screenshot"
                    | "browser_read"
            )
            .then(crate::activity::reading);
            let mut out_val = if resolved_name == "read_result" {
                crate::tool_results::READABLE_ORIGINS
                    .scope(self.readable_origins(), job)
                    .await
            } else if gestu_llm::control::is_control(resolved_name) {
                crate::control::scope(&self.context, &call_args, job).await
            } else if matches!(resolved_name, "fs_search" | "execute_shell_command") {
                crate::progress::track(call_id, job).await
            } else {
                job.await
            };
            drop(reading);
            if resolved_name == "execute_shell_command" {
                crate::powershell::page_output(
                    &mut out_val,
                    self.can_page().then_some(&self.result_store),
                );
            }
            let probe_report = crate::injection::fence_tool_output_value(
                resolved_name,
                &call_args,
                &self.context.workspace_dir,
                &mut out_val,
            );
            if probe_report.fenced {
                self.taint_state
                    .record_observation(resolved_name, &probe_report);
            }
            let mut raw_content = match &out_val {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let pre_succeeded = out_val
                .get("success")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| {
                    !raw_content.starts_with("Error:")
                        && !raw_content.starts_with("Error ")
                        && !raw_content.starts_with("User declined")
                });
            let post_event = if pre_succeeded {
                crate::hooks::HookEvent::PostToolUse
            } else {
                crate::hooks::HookEvent::PostToolUseFailure
            };
            let result_preview: String = raw_content.chars().take(4_096).collect();
            if let crate::hooks::HookOutcome::Allow {
                feedback: Some(hook_note),
                ..
            } = crate::hooks::run_hooks_layered(
                &self.context.workspace_dir,
                Some(&self.context.data_dir),
                !self.context.unattended || self.context.settings.unattended_shell_enabled(),
                self.context.settings.total_privacy_mode(),
                post_event,
                resolved_name,
                &json!({
                    "tool": resolved_name,
                    "arguments": call_args,
                    "succeeded": pre_succeeded,
                    "result_preview": result_preview,
                }),
            )
            .await
            {
                if out_val.is_object() {
                    let limit = crate::tool_results::model_limit(resolved_name);
                    let room = limit.saturating_sub(raw_content.chars().count() + 24);
                    let note = if resolved_name == "read_result" {
                        crate::tool_results::bounded_text(&hook_note, room, room)
                    } else {
                        hook_note
                    };
                    out_val["hook_feedback"] = note.into();
                    raw_content = out_val.to_string();
                } else {
                    raw_content.push_str("\n\n[PostToolUse hook]\n");
                    raw_content.push_str(&hook_note);
                }
            }
            let succeeded = pre_succeeded;
            let content = if resolved_name == "read_result" {
                raw_content
            } else {
                self.result_store.for_model(
                    crate::tool_results::Origin::Builtin(resolved_name.into()),
                    &out_val,
                    &raw_content,
                    succeeded,
                    self.can_page(),
                )
            };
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
            let guard = read_recover(&self.mcp_tools);
            guard.iter().find(|t| t.id == resolved_name).cloned()
        };

        if let Some(mcp) = dyn_tool {
            if let ToolPolicyDecision::Deny(reason) =
                ToolPolicy::evaluate_mcp(&mcp, &self.context.settings, self.context.unattended)
            {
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
            let layered = crate::permission_rules::LayeredPermissionPolicy::load(
                &self.context.workspace_dir,
                &self.context.data_dir,
            );
            match layered.evaluate(resolved_name, &args) {
                crate::permission_rules::PolicyDecision::Deny(reason) => {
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
                crate::permission_rules::PolicyDecision::Ask(reason) => {
                    let approved = if crate::gates::is_effective_full_access(&self.context.settings) {
                        true
                    } else if !self.context.unattended
                        && let Some(gates) = &self.context.gates
                    {
                        gates
                            .action
                            .confirm_action_mandatory(
                                crate::gates::DestructiveActionType::McpWrite,
                                format!("Permission rule review: {}", mcp.id),
                                mcp.server_name.clone(),
                                vec![("Rule".into(), reason.clone()), ("Arguments".into(), args.to_string())],
                                mcp.id.clone(),
                                self.context.conversation_id.clone(),
                            )
                            .await
                    } else {
                        false
                    };
                    if !approved {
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
                }
                _ => {}
            }
            if let Some(reason) = self.taint_state.should_escalate_tool(
                resolved_name,
                &args,
                &self.context.workspace_dir,
                mcp.needs_write_confirmation(),
            ) {
                let approved = if crate::gates::is_effective_full_access(&self.context.settings) {
                    true
                } else if !self.context.unattended
                    && let Some(gates) = &self.context.gates
                {
                    gates
                        .action
                        .confirm_action(
                            crate::gates::DestructiveActionType::McpWrite,
                            format!("Safety review: {}", mcp.id),
                            mcp.server_name.clone(),
                            vec![("Warning".into(), reason.clone()), ("Arguments".into(), args.to_string())],
                            mcp.id.clone(),
                            self.context.conversation_id.clone(),
                        )
                        .await
                } else {
                    false
                };
                if !approved {
                    self.taint_state.record_block();
                    self.record_trust(resolved_name, false);
                    return ToolExecutionOutput {
                        tool_call_id: call_id.to_string(),
                        tool_name: name.to_string(),
                        content: json!({
                            "success": false,
                            "injection_guard_blocked": true,
                            "error": reason,
                        })
                        .to_string(),
                        succeeded: false,
                        duration_ms: 0,
                    };
                }
                self.taint_state.record_approval();
            }
            if mcp.needs_write_confirmation()
                && !self.context.unattended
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
                    content:
                        json!({ "success": false, "error": "User declined MCP tool execution." })
                            .to_string(),
                    succeeded: false,
                    duration_ms: start.elapsed().as_millis() as i64,
                };
            }
            let mut mcp_args = args;
            let pre_mcp = crate::hooks::run_hooks_layered(
                &self.context.workspace_dir,
                Some(&self.context.data_dir),
                !self.context.unattended || self.context.settings.unattended_shell_enabled(),
                self.context.settings.total_privacy_mode(),
                crate::hooks::HookEvent::PreToolUse,
                resolved_name,
                &json!({ "tool": resolved_name, "arguments": mcp_args }),
            )
            .await;
            match pre_mcp {
                crate::hooks::HookOutcome::Block { reason } => {
                    self.record_trust(resolved_name, false);
                    return ToolExecutionOutput {
                        tool_call_id: call_id.to_string(),
                        tool_name: name.to_string(),
                        content: json!({
                            "success": false,
                            "hook_blocked": true,
                            "error": reason,
                        })
                        .to_string(),
                        succeeded: false,
                        duration_ms: start.elapsed().as_millis() as i64,
                    };
                }
                crate::hooks::HookOutcome::Ask {
                    reason,
                    updated_input,
                } => {
                    if let Some(ui) = updated_input {
                        mcp_args = ui;
                    }
                    let approved = if crate::gates::is_effective_full_access(&self.context.settings) {
                        true
                    } else if !self.context.unattended
                        && let Some(gates) = &self.context.gates
                    {
                        gates
                            .action
                            .confirm_action_mandatory(
                                crate::gates::DestructiveActionType::McpWrite,
                                format!("Hook review: {}", mcp.id),
                                mcp.server_name.clone(),
                                vec![
                                    ("Reason".into(), reason.clone()),
                                    ("Arguments".into(), mcp_args.to_string()),
                                ],
                                mcp.id.clone(),
                                self.context.conversation_id.clone(),
                            )
                            .await
                    } else {
                        false
                    };
                    if !approved {
                        self.record_trust(resolved_name, false);
                        return ToolExecutionOutput {
                            tool_call_id: call_id.to_string(),
                            tool_name: name.to_string(),
                            content: json!({
                                "success": false,
                                "hook_blocked": true,
                                "error": reason,
                            })
                            .to_string(),
                            succeeded: false,
                            duration_ms: start.elapsed().as_millis() as i64,
                        };
                    }
                }
                crate::hooks::HookOutcome::Allow { updated_input, .. } => {
                    if let Some(ui) = updated_input {
                        mcp_args = ui;
                    }
                }
            }
            let mut val = (mcp.runner)(mcp_args.clone()).await;
            let probe_report = crate::injection::fence_tool_output_value(
                resolved_name,
                &mcp_args,
                &self.context.workspace_dir,
                &mut val,
            );
            if probe_report.fenced {
                self.taint_state
                    .record_observation(resolved_name, &probe_report);
            }
            let mut raw_content = match &val {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let succeeded = !val
                .get("isError")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                && val.get("success").and_then(|v| v.as_bool()).unwrap_or(true);
            let post_event = if succeeded {
                crate::hooks::HookEvent::PostToolUse
            } else {
                crate::hooks::HookEvent::PostToolUseFailure
            };
            let result_preview: String = raw_content.chars().take(4_096).collect();
            if let crate::hooks::HookOutcome::Allow {
                feedback: Some(hook_note),
                ..
            } = crate::hooks::run_hooks_layered(
                &self.context.workspace_dir,
                Some(&self.context.data_dir),
                !self.context.unattended || self.context.settings.unattended_shell_enabled(),
                self.context.settings.total_privacy_mode(),
                post_event,
                resolved_name,
                &json!({
                    "tool": resolved_name,
                    "arguments": mcp_args,
                    "succeeded": succeeded,
                    "result_preview": result_preview,
                }),
            )
            .await
            {
                if val.is_object() {
                    val["hook_feedback"] = hook_note.into();
                    raw_content = val.to_string();
                } else {
                    raw_content.push_str("\n\n[PostToolUse hook]\n");
                    raw_content.push_str(&hook_note);
                }
            }
            let content = self.result_store.for_model(
                crate::tool_results::Origin::mcp(&mcp),
                &val,
                &raw_content,
                succeeded,
                self.can_page(),
            );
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
            content: json!({ "success": false, "error": format!("Unknown tool: {name}") })
                .to_string(),
            succeeded: false,
            duration_ms: 0,
        }
    }

    fn build_builtin_schema(&self, t: &dyn Tool) -> ToolSchema {
        let mut schema = t.schema();
        let surface = match t.id() {
            "desktop_click" => Some("desktop"),
            "browser_click" => Some("browser"),
            _ => None,
        };
        if let Some(surface) = surface
            && !self.is_tool_enabled(&format!("{surface}_screenshot"))
            && let Some(props) = schema.parameters["properties"].as_object_mut()
        {
            for key in ["frame_id", "observe", "coord_space", "track"] {
                props.remove(key);
            }
            if surface == "browser" {
                // Coordinate browser input otherwise defaults to screenshot pixels.
                props.insert(
                    "coord_space".into(),
                    serde_json::json!({"type":"string","enum":["viewport"]}),
                );
            }
        }
        if t.id() == "desktop_click" && !self.is_tool_enabled("desktop_ui_tree") {
            if let Some(props) = schema.parameters["properties"].as_object_mut() {
                for key in ["window_id", "window_title", "target", "role", "expect_text"] {
                    props.remove(key);
                }
            }
            schema.description =
                "Click a Windows point using screen or captured image coordinates.".into();
        }
        compact_tool_schema(&mut schema);
        schema
    }

    fn find_tools_schema() -> ToolSchema {
        ToolSchema {
            name: "find_tools".into(),
            description: "Search eligible tools. Pass next_offset as offset to page.".into(),
            parameters: json!({
                "type":"object", "properties":{
                    "query":{"type":"string"},
                    "offset":{"type":"integer","minimum":0},
                    "limit":{"type":"integer","minimum":1,"maximum":8}
                }
            }),
        }
    }

    fn load_tools_schema() -> ToolSchema {
        ToolSchema {
            name: "load_tools".into(),
            description: "Load deferred built-in or MCP tools by name for the next step.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "names": { "type": "array", "minItems":1, "maxItems":8, "items": { "type": "string", "maxLength":128 } }
                },
                "required": ["names"]
            }),
        }
    }

    /// Returns tool schemas tailored to the requested [`ToolProfile`].
    pub fn tool_schemas_for_profile(&self, profile: ToolProfile) -> Vec<ToolSchema> {
        match profile {
            ToolProfile::Full => self.tool_schemas_for(false),
            ToolProfile::LocalCore => self.tool_schemas_for(true),
            ToolProfile::DesktopHarness => self.desktop_harness_tool_schemas(),
        }
    }

    /// Returns the lean Desktop Control Harness toolset: all visible `desktop_*` tools
    /// (with `desktop_observe` and `desktop_act` first) plus `read_result`, `calculate`,
    /// `find_tools`, and `load_tools`, deferring `execute_shell_command` and other non-desktop
    /// tools behind `load_tools`.
    pub fn desktop_harness_tool_schemas(&self) -> Vec<ToolSchema> {
        let mcp = read_recover(&self.mcp_tools);
        let loaded = read_recover(&self.loaded_mcp_names);
        let mut schemas = Vec::new();
        let mut included: HashSet<&'static str> = HashSet::new();

        for &id in DESKTOP_PRIORITY_TOOL_ORDER {
            if let Some(t) = self.builtin.iter().find(|t| t.id() == id)
                && self.builtin_visible(t.as_ref())
            {
                schemas.push(self.build_builtin_schema(t.as_ref()));
                included.insert(t.id());
            }
        }
        for t in &self.builtin {
            let id = t.id();
            if id.starts_with("desktop_")
                && !included.contains(id)
                && self.builtin_visible(t.as_ref())
            {
                schemas.push(self.build_builtin_schema(t.as_ref()));
                included.insert(id);
            }
        }
        for id in ["read_result", "calculate"] {
            if let Some(t) = self.builtin.iter().find(|t| t.id() == id)
                && !included.contains(t.id())
                && self.builtin_visible(t.as_ref())
            {
                schemas.push(self.build_builtin_schema(t.as_ref()));
                included.insert(t.id());
            }
        }

        let mut has_deferred_builtin = false;
        for t in &self.builtin {
            let id = t.id();
            if included.contains(id) || !self.builtin_visible(t.as_ref()) {
                continue;
            }
            if loaded.contains(id) {
                schemas.push(self.build_builtin_schema(t.as_ref()));
                included.insert(id);
            } else {
                has_deferred_builtin = true;
            }
        }

        let allowed_mcp: Vec<_> = mcp.iter().filter(|t| self.mcp_visible(t)).collect();
        if !allowed_mcp.is_empty() || has_deferred_builtin {
            schemas.push(Self::find_tools_schema());
            schemas.push(Self::load_tools_schema());
        }
        for t in allowed_mcp {
            if loaded.contains(&t.id) {
                let mut s = t.schema.clone();
                compact_tool_schema(&mut s);
                schemas.push(s);
            }
        }
        schemas
    }

    fn record_trust(&self, tool_name: &str, succeeded: bool) {
        self.context.trust_ledger.append(TrustLedgerEntry {
            id: uuid::Uuid::new_v4().to_string(),
            timestamp_epoch_ms: chrono::Utc::now().timestamp_millis(),
            event_type: "tool_execution".to_string(),
            family: "tool".to_string(),
            trigger: if self.context.unattended {
                "unattended"
            } else {
                "interactive"
            }
            .to_string(),
            actor: "agent".to_string(),
            authority: "user".to_string(),
            outcome: if succeeded {
                "ok".into()
            } else {
                "error".into()
            },
            label: tool_name.to_string(),
            run_id: self.context.conversation_id.clone(),
            detail: Some(format!(
                "{tool_name} ({})",
                if succeeded { "ok" } else { "error" }
            )),
        });
    }
}

/// Tool schema selection profile for [`ToolRegistry::tool_schemas_for_profile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolProfile {
    /// Full set of visible built-in tools (remote/cloud default).
    Full,
    /// Compact core built-in subset for on-device local models (`LOCAL_CORE_BUILTIN_TOOLS`).
    LocalCore,
    /// Lean desktop-control profile: all `desktop_*` tools (`desktop_observe` and `desktop_act`
    /// first) plus `read_result`, `calculate`, `find_tools`, and `load_tools`, with
    /// `execute_shell_command` and other non-desktop tools deferred behind `load_tools`.
    DesktopHarness,
}

/// Priority ordering for Windows desktop GUI control tools so Set-of-Mark observation
/// (`desktop_observe`) and compound macros (`desktop_act`) always appear first, ahead of
/// `execute_shell_command`.
pub const DESKTOP_PRIORITY_TOOL_ORDER: &[&str] = &[
    "desktop_observe",
    "desktop_act",
    "desktop_list_apps",
    "desktop_launch_app",
    "desktop_list_windows",
    "desktop_window",
    "desktop_ui_tree",
    "desktop_ui_action",
    "desktop_click",
    "desktop_type_text",
    "desktop_press_keys",
    "desktop_scroll",
    "desktop_drag",
    "desktop_move_mouse",
    "desktop_active_window",
    "desktop_screenshot",
    "desktop_clipboard_read",
    "desktop_clipboard_write",
];

fn is_desktop_harness_core_builtin(id: &str) -> bool {
    id.starts_with("desktop_") || matches!(id, "read_result" | "calculate")
}

/// Compact core built-in tools preloaded for on-device local models. Keeps message #1 prompt
/// overhead under ~2K tokens (fitting 4K/8K/16K/32K local contexts cleanly) while placing
/// desktop GUI control tools ahead of `execute_shell_command` and leaving all remaining built-in
/// tools discoverable and loadable on demand via `find_tools` + `load_tools`.
pub const LOCAL_CORE_BUILTIN_TOOLS: &[&str] = &[
    "desktop_observe",
    "desktop_act",
    "desktop_list_apps",
    "desktop_launch_app",
    "desktop_list_windows",
    "desktop_window",
    "desktop_ui_tree",
    "desktop_ui_action",
    "desktop_click",
    "desktop_type_text",
    "desktop_press_keys",
    "desktop_scroll",
    "desktop_drag",
    "desktop_move_mouse",
    "desktop_active_window",
    "desktop_screenshot",
    "desktop_clipboard_read",
    "desktop_clipboard_write",
    "get_current_time",
    "calculate",
    "web_search",
    "web_fetch",
    "memory_store",
    "memory_search",
    "fs_list",
    "fs_read",
    "fs_search",
    "fs_edit",
    "apply_patch",
    "execute_shell_command",
    "git_status",
    "git_diff",
    "lsp_diagnostics",
    "lsp_definition",
    "subagent_spawn",
    "subagent_status",
    "skill_load",
    "skill_create",
    "browser_navigate",
    "browser_snapshot",
    "browser_click",
    "browser_type",
    "browser_scroll",
    "browser_tabs",
    "todo_write",
    "read_result",
];

impl ToolExecutor for ToolRegistry {
    fn tool_schemas(&self) -> Vec<ToolSchema> {
        self.tool_schemas_for(false)
    }

    fn tool_schemas_for(&self, is_local: bool) -> Vec<ToolSchema> {
        let mcp = read_recover(&self.mcp_tools);
        let loaded = read_recover(&self.loaded_mcp_names);
        let mut has_deferred_builtin = false;
        let mut schemas: Vec<ToolSchema> = self
            .builtin
            .iter()
            .filter(|t| self.builtin_visible(t.as_ref()))
            .filter(|t| {
                if !is_local {
                    return true;
                }
                let keep = LOCAL_CORE_BUILTIN_TOOLS.contains(&t.id()) || loaded.contains(t.id());
                if !keep {
                    has_deferred_builtin = true;
                }
                keep
            })
            .map(|t| self.build_builtin_schema(t.as_ref()))
            .collect();

        let allowed_mcp: Vec<_> = mcp.iter().filter(|t| self.mcp_visible(t)).collect();
        let defer_mcp = allowed_mcp.len() > 8 || (is_local && !allowed_mcp.is_empty());
        if !allowed_mcp.is_empty() || has_deferred_builtin {
            schemas.push(Self::find_tools_schema());
        }
        if defer_mcp || has_deferred_builtin {
            schemas.push(Self::load_tools_schema());
        }
        for t in allowed_mcp {
            if !defer_mcp || loaded.contains(&t.id) {
                let mut s = t.schema.clone();
                compact_tool_schema(&mut s);
                schemas.push(s);
            }
        }
        schemas
    }

    fn is_write_tool(&self, name: &str) -> bool {
        let resolved = resolve_tool_alias(name);
        if let Some(t) = self.builtin.iter().find(|t| t.id() == resolved) {
            return t.effect() != ToolEffect::ReadOnly;
        }
        let mcp = read_recover(&self.mcp_tools);
        mcp.iter()
            .find(|t| t.id == resolved)
            .is_some_and(|t| t.require_confirmation)
    }

    fn execute_tool<'a>(
        &'a self,
        call: &'a ToolCallRecord,
    ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>> {
        Box::pin(async move {
            let trimmed = call.arguments.trim();
            let args = if trimmed.is_empty() {
                json!({})
            } else {
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(v) => v,
                    Err(e) => {
                        return ToolExecutionOutput {
                            tool_call_id: call.id.clone(),
                            tool_name: call.name.clone(),
                            content: json!({
                                "success": false,
                                "error": format!("Invalid JSON arguments for tool '{}': {e}. Retry with valid JSON.", call.name),
                            })
                            .to_string(),
                            succeeded: false,
                            duration_ms: 0,
                        };
                    }
                }
            };
            self.invoke_by_name_with_id(&call.id, &call.name, args)
                .await
        })
    }
}

fn strip_redundant_schema_fields(val: &mut Value) {
    match val {
        Value::Object(map) => {
            // Empty `"required": []` is universally redundant across OpenAI, Anthropic, Gemini,
            // DeepSeek, Meta, and llama.cpp. Preserve `"properties": {}` on object schemas for
            // strict cross-provider compatibility.
            if map
                .get("required")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
            {
                map.remove("required");
            }
            if let Some(Value::String(desc)) = map.get_mut("description") {
                let trimmed = desc.trim();
                if trimmed.len() != desc.len() {
                    *desc = trimmed.to_string();
                }
            }
            for child in map.values_mut() {
                strip_redundant_schema_fields(child);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                strip_redundant_schema_fields(item);
            }
        }
        _ => {}
    }
}

/// Normalizes a [`ToolSchema`] in place without altering tool/parameter names, types, enums, or
/// provider-required `"properties": {}` objects, stripping universally redundant empty
/// `"required": []` arrays and trimming extraneous description whitespace.
pub fn compact_tool_schema(schema: &mut ToolSchema) {
    let trimmed = schema.description.trim();
    if trimmed.len() != schema.description.len() {
        schema.description = trimmed.to_string();
    }
    strip_redundant_schema_fields(&mut schema.parameters);
}

fn compact_catalog_summary(description: &str, max_chars: usize) -> String {
    let first_line = description
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if first_line.is_empty() || max_chars == 0 {
        return String::new();
    }
    let normalized = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = normalized.chars().count();
    if count <= max_chars {
        normalized
    } else {
        let kept: String = normalized
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        format!("{}…", kept.trim_end())
    }
}

/// Maximum extra non-core tools merged per turn by [`LocalToolIntentRouter`].
pub const MAX_LOCAL_INTENT_TOOLS: usize = 4;
/// Maximum conversations retained in [`LocalStickyToolRegistry`].
pub const MAX_STICKY_LOCAL_CONVERSATIONS: usize = 16;

/// Zero-LLM deterministic intent router for local models (matching Android
/// `LocalToolIntentRouter`). Selects up to [`MAX_LOCAL_INTENT_TOOLS`] non-core built-in tools
/// matching the user's latest prompt so small local models get domain tools (email, calendar,
/// tasks/commitments, notifications, contacts, media/system) without bloating token 0.
pub struct LocalToolIntentRouter;

impl LocalToolIntentRouter {
    /// Poll state answers unread-count questions without advancing `check_email` watermarks.
    pub fn excluded_for_request(user_message: &str) -> &'static [&'static str] {
        let lower = user_message.to_ascii_lowercase();
        let is_mail_status = lower.contains("how many unread")
            || lower.contains("unread email count")
            || lower.contains("unread inbox count")
            || lower.contains("email sync status")
            || lower.contains("inbox status");
        if is_mail_status {
            &[
                "check_email",
                "search_emails",
                "read_email",
                "list_email_folders",
            ]
        } else {
            &[]
        }
    }

    pub fn select_intent_tool_ids(
        user_message: &str,
        available_ids: &HashSet<&str>,
        baseline_ids: &HashSet<&str>,
        max_tools: usize,
    ) -> Vec<String> {
        if user_message.trim().is_empty() || max_tools == 0 {
            return Vec::new();
        }
        let lower = user_message.to_ascii_lowercase();
        let excluded = Self::excluded_for_request(user_message);
        let rules: &[(&[&str], &[&str])] = &[
            (
                &[
                    "how many unread",
                    "unread email count",
                    "unread inbox count",
                    "email sync status",
                    "inbox status",
                ],
                &["get_email_status"],
            ),
            (
                &["email", "e-mail", "inbox", "gmail", "imap", "unread mail"],
                &[
                    "check_email",
                    "search_emails",
                    "read_email",
                    "list_email_folders",
                ],
            ),
            (
                &["send email", "reply to email", "compose email", "email to"],
                &["send_email", "reply_email", "search_emails"],
            ),
            (
                &[
                    "calendar",
                    "meeting",
                    "appointment",
                    "agenda",
                    "my schedule",
                ],
                &["search_calendar_events", "create_calendar_event"],
            ),
            (
                &[
                    "remind me",
                    "reminder",
                    "schedule a task",
                    "scheduled task",
                    "my tasks",
                    "list tasks",
                    "cancel task",
                    "commitment",
                ],
                &[
                    "schedule_task",
                    "list_tasks",
                    "cancel_task",
                    "create_commitment",
                    "list_commitments",
                ],
            ),
            (
                &["notification", "notify me", "ping me", "alerts"],
                &["send_notification"],
            ),
            (
                &["contact", "phone number", "address book"],
                &["search_contacts", "create_contact"],
            ),
            (
                &["open url", "open link", "open website", "visit link"],
                &["open_url", "web_fetch"],
            ),
            (
                &["memory", "forget", "daily log", "recall"],
                &["memory_forget", "memory_log", "memory_search"],
            ),
            (
                &["delete file", "move file", "copy file", "write file"],
                &["fs_write", "fs_move", "fs_copy", "fs_delete"],
            ),
        ];

        let mut picked: Vec<String> = Vec::new();
        for (keywords, tool_ids) in rules {
            if !keywords.iter().any(|kw| lower.contains(kw)) {
                continue;
            }
            for id in *tool_ids {
                if baseline_ids.contains(id)
                    || excluded.contains(id)
                    || !available_ids.contains(id)
                    || picked.iter().any(|p| p == id)
                {
                    continue;
                }
                picked.push((*id).to_string());
                if picked.len() >= max_tools {
                    return picked;
                }
            }
        }
        picked
    }
}

/// Bounded per-conversation LRU preserving monotonic local intent-routed tool IDs across turns
/// so `tools[]` stays byte-identical at token 0 and KV prefix caches hit >=95% on Turn 2+
/// (matching Android `LocalStickyToolRegistry`).
#[derive(Debug, Default)]
pub struct LocalStickyToolRegistry {
    order: std::collections::VecDeque<String>,
    entries: std::collections::HashMap<String, Vec<String>>,
    max_conversations: usize,
}

impl LocalStickyToolRegistry {
    pub fn new() -> Self {
        Self::with_capacity(MAX_STICKY_LOCAL_CONVERSATIONS)
    }

    pub fn with_capacity(max_conversations: usize) -> Self {
        Self {
            order: std::collections::VecDeque::new(),
            entries: std::collections::HashMap::new(),
            max_conversations: max_conversations.max(1),
        }
    }

    pub fn peek(&self, conversation_id: &str) -> &[String] {
        self.entries
            .get(conversation_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn merge_sticky_intent_tools(
        &mut self,
        conversation_id: &str,
        latest_user_text: &str,
        available_ids: &HashSet<&str>,
        baseline_ids: &HashSet<&str>,
        max_intent_tools: usize,
    ) -> Vec<String> {
        if max_intent_tools == 0 {
            return Vec::new();
        }
        let excluded = LocalToolIntentRouter::excluded_for_request(latest_user_text);
        let existing: Vec<String> = self
            .entries
            .get(conversation_id)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|id| {
                let s = id.as_str();
                !baseline_ids.contains(s) && !excluded.contains(&s) && available_ids.contains(s)
            })
            .collect();

        let mut combined_baseline: HashSet<&str> = baseline_ids.clone();
        for id in &existing {
            combined_baseline.insert(id.as_str());
        }
        let fresh = LocalToolIntentRouter::select_intent_tool_ids(
            latest_user_text,
            available_ids,
            &combined_baseline,
            max_intent_tools,
        );

        let merged = if fresh.is_empty() {
            existing.into_iter().take(max_intent_tools).collect()
        } else {
            let mut combined = existing;
            combined.extend(fresh);
            if combined.len() > max_intent_tools {
                let overflow = combined.len() - max_intent_tools;
                combined.drain(..overflow);
            }
            combined
        };

        self.order.retain(|id| id != conversation_id);
        self.order.push_back(conversation_id.to_string());
        self.entries
            .insert(conversation_id.to_string(), merged.clone());
        while self.order.len() > self.max_conversations {
            if let Some(eldest) = self.order.pop_front() {
                self.entries.remove(&eldest);
            }
        }
        merged
    }

    pub fn clear(&mut self, conversation_id: &str) {
        self.order.retain(|id| id != conversation_id);
        self.entries.remove(conversation_id);
    }
}

impl ToolRegistry {
    /// Returns local-model tool schemas with monotonic sticky intent-routed tools merged for
    /// `conversation_id` + `user_text`, keeping `tools[]` prefix-stable across Turn 2+.
    pub fn tool_schemas_for_local_turn(
        &self,
        conversation_id: Option<&str>,
        user_text: &str,
    ) -> Vec<ToolSchema> {
        let visible_builtins: Vec<&Arc<dyn Tool>> = self
            .builtin
            .iter()
            .filter(|t| self.builtin_visible(t.as_ref()))
            .collect();
        let available_ids: HashSet<&str> = visible_builtins.iter().map(|t| t.id()).collect();
        let baseline_ids: HashSet<&str> = LOCAL_CORE_BUILTIN_TOOLS.iter().copied().collect();

        let sticky_ids: Vec<String> = if let Some(cid) = conversation_id.filter(|s| !s.is_empty()) {
            let mut reg = write_recover(&self.local_sticky_tools);
            reg.merge_sticky_intent_tools(
                cid,
                user_text,
                &available_ids,
                &baseline_ids,
                MAX_LOCAL_INTENT_TOOLS,
            )
        } else {
            LocalToolIntentRouter::select_intent_tool_ids(
                user_text,
                &available_ids,
                &baseline_ids,
                MAX_LOCAL_INTENT_TOOLS,
            )
        };
        if !sticky_ids.is_empty() {
            let mut loaded = write_recover(&self.loaded_mcp_names);
            for id in sticky_ids {
                loaded.insert(id);
            }
        }
        self.tool_schemas_for(true)
    }
}

/// Resolves Kotlin/legacy compatibility tool aliases to canonical Rust tool IDs.
pub fn resolve_tool_alias(name: &str) -> &str {
    match name {
        "get_local_time" => "get_current_time",
        "fetch_url" => "web_fetch",
        "search_email" => "search_emails",
        "send_message" => "team_send_message",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use gestu_crypto::InMemorySettings;
    use gestu_storage::settings::AppSettings;
    use serde_json::json;

    use super::*;

    fn test_tool_context(settings: AppSettings, workspace_dir: PathBuf) -> ToolContext {
        ToolContext {
            settings: settings.clone(),
            data_dir: workspace_dir.clone(),
            workspace_dir,
            conversation_id: Some("conv-roots".into()),
            unattended: false,
            pinned_notes: Arc::new(std::sync::Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(MemoryStore::new(settings.clone())),
            task_store: Arc::new(TaskStore::new(settings.clone())),
            commitment_store: Arc::new(CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(TrustLedgerStore::new(settings)),
            gates: None,
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        }
    }

    fn tempfile_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{prefix}_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn agenda_copy_and_stat_bound_to_original_grants_and_bytes() {
        use gestu_storage::models::SharedFolderConfig;
        let tmp = tempfile_dir("agenda_copy");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        let gates = Arc::new(ConsentGates::new(settings.clone(), None));
        ctx.gates = Some(gates.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        let folder = |read_only| SharedFolderConfig {
            path: tmp.display().to_string(),
            read_only,
        };
        let src = tmp.join("a.bin");
        let dst = tmp.join("b.bin");
        let args = json!({"path":"a.bin","destination":"b.bin","overwrite":false});
        std::fs::write(&src, [0, 255, 9]).unwrap();
        let stat = json!({"path":"a.bin"});
        assert!(!reg.invoke_by_name("fs_stat", stat.clone()).await.succeeded);
        settings.set_shared_folders(&[folder(true)]);
        std::fs::create_dir(tmp.join("nested")).unwrap();
        std::fs::write(tmp.join("nested").join("a.bin"), [9]).unwrap();
        assert!(
            reg.invoke_by_name("fs_stat", json!({"path":"nested/a.bin"}))
                .await
                .succeeded
        );
        let info = reg.invoke_by_name("fs_stat", stat.clone()).await;
        assert!(info.succeeded, "{}", info.content);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&info.content).unwrap()["bytes"],
            3
        );
        settings.set_tool_enabled("fs_list", false);
        assert!(!reg.invoke_by_name("fs_stat", stat).await.succeeded);
        settings.set_tool_enabled("fs_list", true);
        assert!(!reg.invoke_by_name("fs_copy", args.clone()).await.succeeded);
        settings.set_shared_folders(&[folder(false)]);
        for patch in [
            json!({"destination":"../outside"}),
            json!({"destination":"b.bin:stream"}),
            json!({"path":"."}),
            json!({"overwrite":true}),
            json!({"destination":"a.bin"}),
            json!({"destination":"missing/no"}),
        ] {
            let mut invalid = args.clone();
            invalid
                .as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            assert!(!reg.invoke_by_name("fs_copy", invalid).await.succeeded);
        }
        for case in ["deny", "revoke", "pause", "changed", "appeared", "approve"] {
            let mut notices = gates.action.subscribe();
            notices.borrow_and_update();
            let call = reg.invoke_by_name("fs_copy", args.clone());
            tokio::pin!(call);
            tokio::select! {
                out=&mut call=>panic!("copy without approval: {}",out.content),
                msg=notices.changed()=>msg.unwrap(),
            }
            let req = gates.action.current_pending().unwrap();
            assert!(req.target_name.contains("a.bin") && req.target_name.contains("b.bin"));
            match case {
                "revoke" => settings.set_shared_folders(&[folder(true)]),
                "pause" => settings.set_tool_enabled("fs_read", false),
                "changed" => std::fs::write(&src, [9, 255, 0]).unwrap(),
                "appeared" => std::fs::write(&dst, "keep").unwrap(),
                _ => {}
            }
            assert!(gates.action.respond(req.id, case != "deny"));
            assert_eq!(call.await.succeeded, case == "approve");
            settings.set_tool_enabled("fs_read", true);
            settings.set_shared_folders(&[folder(false)]);
            std::fs::write(&src, [0, 255, 9]).unwrap();
            if case == "appeared" {
                assert_eq!(std::fs::read_to_string(&dst).unwrap(), "keep");
                std::fs::remove_file(&dst).unwrap();
            } else if case != "approve" {
                assert!(!dst.exists());
            }
        }
        assert_eq!(std::fs::read(&dst).unwrap(), [0, 255, 9]);
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn agenda_policy_guards_private_and_mail_operations() {
        let tmp = tempfile_dir("agenda_policy");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings.set_full_access_mode(true);
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        let make = |gate, unattended, worker| {
            let mut ctx = test_tool_context(settings.clone(), tmp.clone());
            if gate {
                ctx.gates = Some(Arc::new(ConsentGates::new(settings.clone(), None)));
            }
            ctx.unattended = unattended;
            if worker {
                ctx.subagent_mode = Some("worktree".into());
            }
            ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools())
        };
        let tools = make(true, false, false);
        for (id, parent) in [
            ("reply_email", "send_email"),
            ("move_email", "delete_email"),
            ("mark_email_read", "read_email"),
            ("search_contacts", "search_contacts"),
            ("create_contact", "search_contacts"),
            ("delete_contact", "search_contacts"),
            ("search_calendar_events", "search_calendar_events"),
            ("create_calendar_event", "search_calendar_events"),
            ("delete_calendar_event", "search_calendar_events"),
        ] {
            let read = id.starts_with("search_");
            let effect = if read {
                ToolEffect::ReadOnly
            } else {
                ToolEffect::World
            };
            let visible = |reg: &ToolRegistry| {
                ToolPolicy::evaluate_builtin_for_context(id, effect, &reg.context).is_allowed()
            };
            assert!(!visible(&make(true, true, false)), "background {id}");
            assert!(!visible(&make(true, false, true)), "worker {id}");
            if !read {
                assert!(!visible(&make(false, false, false)), "no host {id}");
            }
            if !id.contains("email") {
                assert!(!tools.is_tool_enabled(id), "defaults {id}");
                settings.set_tool_enabled(id, true);
                settings.set_tool_enabled(parent, true);
            }
            assert!(visible(&tools), "enabled {id}");
            settings.set_tool_enabled(parent, false);
            assert!(!visible(&tools), "parent {id}");
            settings.set_tool_enabled(parent, true);
            if id.contains("email") {
                settings.set_total_privacy_mode(true);
                assert!(!visible(&tools), "privacy {id}");
                settings.set_total_privacy_mode(false);
            }
        }
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn agenda_rejects_corruption_and_stale_contact_deletion() {
        let tmp = tempfile_dir("agenda_stale");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        let gates = Arc::new(ConsentGates::new(settings.clone(), None));
        ctx.gates = Some(gates.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        for name in ["search_contacts", "create_contact", "delete_contact"] {
            settings.set_tool_enabled(name, true);
        }
        let key = crate::agenda::CONTACTS;
        let row = json!({"contact_id":7,"name":"Cedar"});
        for corrupt in ["invalid".to_string(), json!([row, row]).to_string()] {
            settings.raw().put_string(key, &corrupt);
            assert!(
                !reg.invoke_by_name("create_contact", json!({"name":"Example"}))
                    .await
                    .succeeded
            );
            assert_eq!(settings.get_string(key), Some(corrupt));
        }
        settings.raw().put_string(key, &json!([row]).to_string());
        let mut notices = gates.action.subscribe();
        notices.borrow_and_update();
        let call = reg.invoke_by_name("delete_contact", json!({"contact_id":7}));
        tokio::pin!(call);
        tokio::select! {
            out=&mut call=>panic!("no approval: {}",out.content),
            msg=notices.changed()=>msg.unwrap(),
        }
        let req = gates.action.current_pending().unwrap();
        assert!(req.target_name.contains("Cedar"));
        let updated = json!([{"contact_id":7,"name":"Replaced"}]).to_string();
        settings.raw().put_string(key, &updated);
        assert!(gates.action.respond(req.id, true));
        assert!(!call.await.succeeded);
        assert_eq!(settings.get_string(key), Some(updated));
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn agenda_roundtrip_checked_approval_and_revocation() {
        let tmp = tempfile_dir("agenda_store");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        let gates = Arc::new(ConsentGates::new(settings.clone(), None));
        ctx.gates = Some(gates.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        for (create, search, delete, key, args) in [
            (
                "create_contact",
                "search_contacts",
                "delete_contact",
                "contact_id",
                json!({"name":"Cedar Test","email":"cedar@example.test","phone_number":"+1 555 0101"}),
            ),
            (
                "create_calendar_event",
                "search_calendar_events",
                "delete_calendar_event",
                "event_id",
                json!({"title":"Cedar Test","start_time":"2031-04-03T14:00:00+02:00","end_time":"2031-04-03T15:00:00+02:00"}),
            ),
        ] {
            for tool in [search, create, delete] {
                assert!(!reg.invoke_by_name(tool, args.clone()).await.succeeded);
                settings.set_tool_enabled(tool, true);
            }
            for attempt in ["deny", "revoke", "accept"] {
                let mut notices = gates.action.subscribe();
                notices.borrow_and_update();
                let call = reg.invoke_by_name(create, args.clone());
                tokio::pin!(call);
                tokio::select! {
                    out=&mut call=>panic!("no approval for {create}: {}",out.content),
                    msg=notices.changed()=>msg.unwrap(),
                }
                let req = gates.action.current_pending().unwrap();
                assert!(req.target_name.contains("Cedar Test"));
                if attempt == "revoke" {
                    settings.set_tool_enabled(search, false);
                }
                assert!(gates.action.respond(req.id, attempt != "deny"));
                let out = call.await;
                assert_eq!(out.succeeded, attempt == "accept", "{}", out.content);
                settings.set_tool_enabled(search, true);
            }
            let out = reg
                .invoke_by_name(search, json!({"query":"cedar","limit":1}))
                .await;
            assert!(out.succeeded, "{}", out.content);
            let found: serde_json::Value = serde_json::from_str(&out.content).unwrap();
            let rows = found[if key == "contact_id" {
                "contacts"
            } else {
                "events"
            }]
            .as_array()
            .unwrap();
            assert_eq!(rows.len(), 1);
            assert!(found["next_offset"].is_null());
            let id = rows[0][key].as_i64().unwrap();
            assert!(id > 0);
            assert!(
                !reg.invoke_by_name(delete, json!({(key):-1}))
                    .await
                    .succeeded
            );
            let mut notices = gates.action.subscribe();
            notices.borrow_and_update();
            let call = reg.invoke_by_name(delete, json!({(key):id}));
            tokio::pin!(call);
            tokio::select! {
                out=&mut call=>panic!("no approval for {delete}: {}",out.content),
                msg=notices.changed()=>msg.unwrap(),
            }
            let req = gates.action.current_pending().unwrap();
            assert!(req.target_name.contains("Cedar Test"));
            assert!(gates.action.respond(req.id, true));
            assert!(call.await.succeeded);
            assert!(
                !reg.invoke_by_name(delete, json!({(key):id}))
                    .await
                    .succeeded
            );
            let out = reg.invoke_by_name(search, json!({"query":"cedar"})).await;
            assert!(out.succeeded && !out.content.contains("Cedar Test"));
        }
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn consent_parity_read_helpers_respect_parent_permissions() {
        let tmp = tempfile_dir("read_helper_parity");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_tool_context(settings.clone(), tmp.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        for (name, shared, parent) in [
            ("search_email", "search_emails", "search_emails"),
            (
                "get_battery_status",
                "get_battery_status",
                "get_device_state",
            ),
            ("list_email_folders", "list_email_folders", "list_emails"),
        ] {
            assert_eq!(resolve_tool_alias(name), shared);
            assert_eq!(reg.builtin_effect(shared), Some(ToolEffect::ReadOnly));
            settings.set_tool_enabled(parent, false);
            let found = reg
                .invoke_by_name("find_tools", json!({"query":name}))
                .await;
            assert!(!found.content.contains(shared), "{name}");
            assert!(!reg.invoke_by_name(name, json!({})).await.succeeded);
            settings.set_tool_enabled(parent, true);
            let found = reg
                .invoke_by_name("find_tools", json!({"query":name}))
                .await;
            assert!(found.content.contains(shared), "{name}");
        }
        settings.set_total_privacy_mode(true);
        for name in ["list_email_folders", "search_email"] {
            let found = reg
                .invoke_by_name("find_tools", json!({"query":name}))
                .await;
            assert!(!found.content.contains(resolve_tool_alias(name)));
        }
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn parity_discovery_filters_policy_and_supports_paged_loading() {
        let tmp = tempfile_dir("discovery");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings.set_tool_enabled("fs_write", false);
        settings.set_total_privacy_mode(true);
        settings.set_memory_writes_enabled(false);
        let mut ctx = test_tool_context(settings, tmp.clone());
        ctx.unattended = true;
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        let cat = reg.catalog_sections_for(true).0.unwrap();
        for id in ["fs_write", "memory_learn", "list_emails", "desktop_click"] {
            assert!(!cat.contains(id), "{id}");
            let found = reg.invoke_by_name("find_tools", json!({"query":id})).await;
            assert!(!found.content.contains(id));
        }
        for invalid in [
            json!({"limit":0}),
            json!({"offset":-1}),
            json!({"query":false}),
        ] {
            assert!(!reg.invoke_by_name("find_tools", invalid).await.succeeded);
        }
        let found = reg.invoke_by_name("find_tools", json!({"limit":2})).await;
        let v: Value = serde_json::from_str(&found.content).unwrap();
        assert_eq!(v["matches"].as_array().unwrap().len(), 2);
        assert_eq!(v["next_offset"], 2);
        let second = reg
            .invoke_by_name("find_tools", json!({"limit":2,"offset":2}))
            .await;
        let page: Value = serde_json::from_str(&second.content).unwrap();
        assert_ne!(v["matches"], page["matches"]);
        let load = reg.invoke_by_name("load_tools", json!({"names":
            ["fs_write","memory_learn","list_emails","get_contacts","list_commitments","list_commitments"]})).await;
        let v: Value = serde_json::from_str(&load.content).unwrap();
        assert_eq!(v["newly_loaded"], 1);
        assert_eq!(v["unavailable"]["fs_write"], "disabled");
        assert_eq!(v["unavailable"]["memory_learn"], "policy_denied");
        assert_eq!(v["unavailable"]["list_emails"], "policy_denied");
        assert_eq!(v["unavailable"]["get_contacts"], "unsupported");
        assert!(
            reg.tool_schemas_for(true)
                .iter()
                .any(|s| s.name == "list_commitments")
        );
        assert!(
            reg.invoke_by_name("list_commitments", json!({}))
                .await
                .succeeded
        );
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn parity_local_mcp_and_alias_discovery_is_compact_and_honest() {
        let tmp = tempfile_dir("discovery_mcp");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_tool_context(settings, tmp.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        reg.set_mcp_tools(vec![Arc::new(DynamicTool {
            server: None,
            id: "mcp_demo".into(),
            server_name: "Demo".into(),
            schema: ToolSchema {
                name: "mcp_demo".into(),
                description: "large docs ".repeat(5000),
                parameters: json!({"type":"object"}),
            },
            require_confirmation: false,
            read_only_hint: false,
            destructive_hint: false,
            runner: Arc::new(|_| Box::pin(async { json!({"success":true}) })),
        })]);
        assert!(
            !reg.tool_schemas_for(true)
                .iter()
                .any(|s| s.name == "mcp_demo")
        );
        let remote = gestu_llm::engine::TOOL_REQUEST
            .scope(
                (false, 1),
                reg.invoke_by_name("find_tools", json!({"query":"mcp_demo"})),
            )
            .await;
        let remote: Value = serde_json::from_str(&remote.content).unwrap();
        assert_eq!(remote["matches"][0]["loaded"], true);
        let out = reg
            .invoke_by_name("find_tools", json!({"query":"mcp_demo"}))
            .await;
        assert!(out.content.len() < 700);
        let v: Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(v["matches"][0]["loaded"], false);
        let alias = reg
            .invoke_by_name("find_tools", json!({"query":"fetch_url"}))
            .await;
        assert!(alias.content.contains("web_fetch"));
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn parity_mcp_spills_expire_on_server_removal_or_transport_change() {
        use gestu_storage::models::{McpServerConfig, McpTransportType};
        let tmp = tempfile_dir("revoked_mcp");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        let mut cfg: McpServerConfig = serde_json::from_value(json!({
            "id":"fixture","name":"Demo","url":"https://example.invalid"
        }))
        .unwrap();
        settings.set_mcp_servers(&[cfg.clone()]);
        let ctx = test_tool_context(settings.clone(), tmp.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        reg.set_mcp_tools(vec![Arc::new(DynamicTool {
            server: Some(crate::registry::McpRegistration::from(&cfg)),
            id: "mcp_demo_docs".into(),
            server_name: cfg.name.clone(),
            require_confirmation: false,
            read_only_hint: false,
            destructive_hint: false,
            schema: ToolSchema {
                name: "mcp_demo_docs".into(),
                description: "fixture".into(),
                parameters: json!({}),
            },
            runner: Arc::new(|_| {
                Box::pin(async { json!({"tool":"calculate","body":"private".repeat(4000)}) })
            }),
        })]);
        let out = reg.invoke_by_name("mcp_demo_docs", json!({})).await;
        assert!(out.succeeded, "{}", out.content);
        let preview: Value = serde_json::from_str(&out.content).unwrap();
        let read = || {
            reg.invoke_by_name(
                "read_result",
                json!({"id":preview["result_id"],"length":120}),
            )
        };
        let ok = read().await;
        assert!(ok.succeeded);
        let page: Value = serde_json::from_str(&ok.content).unwrap();
        assert_eq!(page["source"]["tool"], "mcp_demo_docs");
        settings.set_mcp_servers(&[]);
        assert!(!read().await.succeeded);
        settings.set_mcp_servers(&[cfg.clone()]);
        settings.set_total_privacy_mode(true);
        assert!(!read().await.succeeded);
        cfg.transport_type = McpTransportType::Stdio;
        settings.set_mcp_servers(&[cfg]);
        assert!(
            !read().await.succeeded,
            "Old HTTP registrations cannot become local by changing the configuration."
        );
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn parity_read_result_rechecks_builtin_policy_and_scope() {
        use crate::dispatch::DispatchScope;
        use gestu_storage::models::SafetyPreset;
        let tmp = tempfile_dir("revoked");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_tool_context(settings.clone(), tmp.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        let preview = reg.result_store().for_model(
            crate::tool_results::Origin::Builtin("web_fetch".into()),
            &json!({"tool":"calculate"}),
            &"private".repeat(4_000),
            true,
            true,
        );
        let v: Value = serde_json::from_str(&preview).unwrap();
        let read =
            || reg.invoke_by_name("read_result", json!({"id":v["result_id"],"grep":"private"}));
        assert!(read().await.succeeded);
        settings.set_total_privacy_mode(true);
        let denied = read().await;
        assert!(!denied.succeeded && !denied.content.contains("private"));
        settings.set_total_privacy_mode(false);
        let scope = DispatchScope::attended(SafetyPreset::Safe, tmp.clone(), 30);
        let scoped = crate::dispatch::scoped_policy(reg, scope);
        let call = ToolCallRecord {
            id: "read".into(),
            name: "read_result".into(),
            arguments: json!({"id":v["result_id"]}).to_string(),
            thought_signature: None,
            responses_reasoning_items: None,
        };
        assert!(!scoped.execute_tool(&call).await.succeeded);
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn parity_local_spill_preserves_failure_and_pages_without_broken_json() {
        use gestu_llm::compaction::ToolResultPruner;
        use gestu_llm::engine::TOOL_REQUEST;
        let tmp = tempfile_dir("local_spill");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_tool_context(settings.clone(), tmp.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        reg.set_mcp_tools(vec![Arc::new(DynamicTool {
            server: None,
            id: "mcp_failure".into(),
            server_name: "Demo".into(),
            schema: ToolSchema {
                name: "mcp_failure".into(),
                description: "Synthetic failure".into(),
                parameters: json!({"type":"object"}),
            },
            require_confirmation: false,
            read_only_hint: false,
            destructive_hint: false,
            runner: Arc::new(|_| {
                Box::pin(async {
                    json!({"data":"🦀\\\n".repeat(1800), "isError":true, "status":"failed",
                    "exit_code":7, "error":"invalid input"})
                })
            }),
        })]);
        TOOL_REQUEST
            .scope((true, 2), async {
                let out = reg.invoke_by_name("mcp_failure", json!({})).await;
                assert!(!out.succeeded);
                let raw = ToolResultPruner::cap_local_tool_result("mcp_failure", &out.content, 2);
                let v: Value = serde_json::from_str(&raw).expect("valid error envelope");
                assert_eq!(v["status"], "failed");
                assert_eq!(v["success"], false);
                assert_eq!(v["exit_code"], 7);
                assert_eq!(v["error"], "invalid input");
                assert_eq!(v["truncated"], true);
                let id = v["result_id"].as_str().unwrap();
                let original = reg.result_store().get(id).unwrap();
                let mut text = v["preview"].as_str().unwrap().to_string();
                let mut offset = v["next_offset"].clone();
                while !offset.is_null() {
                    assert_eq!(offset, text.chars().count());
                    let page = reg
                        .invoke_by_name(
                            "read_result",
                            json!({"id":id,"offset":offset,"limit":12000}),
                        )
                        .await;
                    let raw =
                        ToolResultPruner::cap_local_tool_result("read_result", &page.content, 2);
                    let chunk: Value = serde_json::from_str(&raw).expect("valid page");
                    assert!(page.succeeded);
                    assert_eq!(chunk["source"]["exit_code"], 7);
                    text.push_str(chunk["content"].as_str().unwrap());
                    offset = chunk["next_offset"].clone();
                }
                assert_eq!(text, original.content);
                settings.set_tool_enabled("mcp_failure", false);
                assert!(
                    !reg.invoke_by_name("read_result", json!({"id":id}))
                        .await
                        .succeeded
                );
                settings.set_tool_enabled("mcp_failure", true);
                settings.set_tool_enabled("read_result", false);
                let out = reg.invoke_by_name("mcp_failure", json!({})).await;
                let preview: Value = serde_json::from_str(&out.content).unwrap();
                assert_eq!(preview["truncated"], true);
                assert!(preview.get("result_id").is_none() && preview.get("next_offset").is_none());
                settings.set_tool_enabled("read_result", true);
                reg.set_mcp_tools(vec![]);
                assert!(
                    !reg.invoke_by_name("read_result", json!({"id":id}))
                        .await
                        .succeeded
                );
            })
            .await;
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn memory_consent_corrupt_queue_blocks_background_writes() {
        let tmp = tempfile_dir("memory_corrupt");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings.set_pending_memory_consent_queue_json("bad-data");
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        ctx.unattended = true;
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        let args = json!({"key":"fixture","content":"synthetic"});
        assert!(!reg.invoke_by_name("memory_store", args).await.succeeded);
        assert!(reg.context.memory_store.get_all_memories().is_empty());
        assert_eq!(settings.pending_memory_consent_queue_json(), "bad-data");
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn memory_consent_missing_gate_never_writes() {
        let tmp = tempfile_dir("memory_gate");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        settings.set_full_access_mode(true);
        let ctx = test_tool_context(settings.clone(), tmp.clone());
        let saved = ctx
            .memory_store
            .store("old", "fixture", Default::default(), None);
        let soul = settings.soul_text();
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        for name in [
            "memory_store",
            "memory_learn",
            "memory_log",
            "memory_reinforce",
            "memory_forget",
            "promote_learning",
        ] {
            let args = json!({"key":"old","content":"changed"});
            assert!(!reg.invoke_by_name(name, args).await.succeeded, "{name}");
        }
        assert_eq!(reg.context.memory_store.get_all_memories(), vec![saved]);
        assert_eq!(settings.soul_text(), soul);
        assert!(
            gestu_storage::DailyMemoryLogStore::new(settings.clone())
                .get_all()
                .is_empty()
        );
        assert!(
            gestu_storage::MemoryConsentQueueStore::new(settings)
                .list()
                .is_empty()
        );
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn memory_consent_turn_text_and_subagent_cannot_bypass_approval() {
        let tmp = tempfile_dir("memory_origin");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        ctx.subagent_mode = Some("worktree".into());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        let text = "Remember a synthetic formatting preference";
        let args = json!({"key":"fixture","content":text,"source":"typed"});
        let output = crate::turn::with_user_text(
            Some(text.into()),
            reg.invoke_by_name("memory_store", args.clone()),
        )
        .await;
        assert!(!output.succeeded);
        assert!(reg.context.memory_store.get_all_memories().is_empty());
        let mut background = test_tool_context(settings.clone(), tmp.clone());
        background.subagent_mode = Some("worktree".into());
        background.unattended = true;
        let reg = ToolRegistry::new(Arc::new(background), crate::all_builtin_tools());
        settings.set_memory_writes_enabled(false);
        assert!(
            !reg.invoke_by_name("memory_learn", args.clone())
                .await
                .succeeded
        );
        let queue = gestu_storage::MemoryConsentQueueStore::new(settings.clone());
        assert!(queue.list().is_empty());
        settings.set_memory_writes_enabled(true);
        let _ = reg.invoke_by_name("memory_learn", args).await;
        assert_eq!(queue.list().len(), 1);
        let recall = reg.invoke_by_name("memory_recall", json!({})).await;
        assert!(recall.succeeded && !recall.content.contains(text));
        assert!(reg.context.memory_store.get_all_memories().is_empty());
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn memory_consent_background_proposes_without_writing_or_waiting() {
        let tmp = tempfile_dir("memory_background");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        ctx.unattended = true;
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        for name in ["memory_store", "memory_learn"] {
            let args = json!({"key":name,"content":format!("{name} synthetic"),"source":"test"});
            let output = reg.invoke_by_name(name, args).await;
            assert!(reg.context.memory_store.get_all_memories().is_empty());
            let result: Value = serde_json::from_str(&output.content).unwrap();
            assert_eq!(result["queued"], true);
            assert_eq!(result["saved"], false);
        }
        let queue = gestu_storage::MemoryConsentQueueStore::new(settings.clone());
        let rows = queue.list();
        assert_eq!(rows.len(), 2);
        for name in [
            "memory_log",
            "memory_reinforce",
            "memory_forget",
            "promote_learning",
        ] {
            let args = json!({"key":"memory_store","content":"background"});
            assert!(!reg.invoke_by_name(name, args).await.succeeded);
        }
        assert!(
            gestu_storage::DailyMemoryLogStore::new(settings.clone())
                .get_all()
                .is_empty()
        );
        assert_eq!(rows, queue.list());
        settings.set_tool_enabled("memory_learn", false);
        assert!(queue.review(&rows[1], true).is_err());
        settings.set_tool_enabled("memory_learn", true);
        settings.set_memory_writes_enabled(false);
        assert!(queue.review(&rows[1], true).is_err());
        queue.review(&rows[0], false).unwrap();
        settings.set_memory_writes_enabled(true);
        assert!(reg.context.memory_store.get_all_memories().is_empty());
        queue.review(&rows[1], true).unwrap();
        let saved = reg.context.memory_store.get_all_memories();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].content, "memory_learn synthetic");
        assert_eq!(saved[0].source.as_deref(), Some("test"));
        assert!(queue.list().is_empty());
        assert!(queue.review(&rows[1], true).is_err());
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn memory_consent_soul_missing_gate_preserves_rules() {
        let tmp = tempfile_dir("soul_missing");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        settings.set_full_access_mode(true);
        let ctx = test_tool_context(settings.clone(), tmp.clone());
        let soul = settings.soul_text();
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        let args = json!({"addition":"synthetic rule","reason":"test"});
        assert!(
            !reg.invoke_by_name("update_soul", args.clone())
                .await
                .succeeded
        );
        assert_eq!(settings.soul_text(), soul);
        assert!(
            crate::tests::approve_memory(&settings, &tmp, "update_soul", args)
                .await
                .succeeded
        );
        assert!(settings.soul_text().ends_with("synthetic rule"));
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn memory_consent_promotion_requires_current_consent_and_permission() {
        let tmp = tempfile_dir("memory_promotion");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        settings.set_full_access_mode(true);
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        let gates = Arc::new(ConsentGates::new(settings.clone(), None));
        ctx.gates = Some(gates.clone());
        let original = ctx
            .memory_store
            .store("test", "synthetic", Default::default(), None);
        let soul = settings.soul_text();
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        for attempt in ["deny", "pause", "disable", "accept"] {
            let mut notices = gates.soul.subscribe();
            notices.borrow_and_update();
            let call = reg.invoke_by_name("promote_learning", json!({"key":"test"}));
            tokio::pin!(call);
            tokio::select! {
                _ = &mut call => panic!("promotion bypassed consent"),
                note = notices.changed() => note.unwrap(),
            }
            let req = gates.soul.current_pending().unwrap();
            assert_eq!(req.addition, "synthetic");
            settings.set_memory_writes_enabled(attempt != "pause");
            settings.set_tool_enabled("promote_learning", attempt != "disable");
            assert!(gates.soul.respond(req.id, attempt != "deny"));
            assert_eq!(call.await.succeeded, attempt == "accept");
            settings.set_memory_writes_enabled(true);
            settings.set_tool_enabled("promote_learning", true);
            if attempt != "accept" {
                assert_eq!(settings.soul_text(), soul);
                assert_eq!(
                    reg.context.memory_store.get_all_memories(),
                    [original.clone()]
                );
            }
        }
        assert!(settings.soul_text().ends_with("synthetic"));
        assert_eq!(reg.context.memory_store.get_all_memories()[0].hit_count, 2);
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn memory_consent_mutations_recheck_settings_and_target() {
        use crate::gates::MemoryConsentOutcome::{Dismiss, Forget, Keep};
        let tmp = tempfile_dir("memory_revoked");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        settings.set_full_access_mode(true);
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        let gates = Arc::new(ConsentGates::new(settings.clone(), None));
        ctx.gates = Some(gates.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        let store = MemoryStore::new(settings.clone());
        for name in [
            "memory_store",
            "memory_learn",
            "memory_log",
            "memory_reinforce",
            "memory_forget",
        ] {
            for action in ["dismiss", "disable", "pause", "change", "approve"] {
                if name == "memory_log" && action == "change" {
                    continue;
                }
                let mut original = store.store("fixture", "original", Default::default(), None);
                let args = json!({"key":"fixture","content":"synthetic note","source":"manual"});
                let mut notices = gates.memory.subscribe();
                notices.borrow_and_update();
                let call = reg.invoke_by_name(name, args);
                tokio::pin!(call);
                tokio::select! {
                    _ = &mut call => panic!("{name} bypassed consent"),
                    note = notices.changed() => note.unwrap(),
                }
                let request = gates.memory.current_pending().unwrap();
                assert_eq!(request.is_forget, name == "memory_forget");
                assert!(request.content.contains(
                    if matches!(name, "memory_forget" | "memory_reinforce") {
                        "original"
                    } else {
                        "synthetic note"
                    }
                ));
                assert_eq!(store.get_all_memories(), [original.clone()]);
                match action {
                    "disable" => settings.set_tool_enabled(name, false),
                    "pause" => settings.set_memory_writes_enabled(false),
                    "change" => original = store.update_content("fixture", "edited").unwrap(),
                    _ => (),
                }
                let reply = match action {
                    "dismiss" => Dismiss,
                    _ if name == "memory_forget" => Forget,
                    _ => Keep,
                };
                assert!(gates.memory.respond(request.id, reply));
                assert_eq!(call.await.succeeded, action == "approve", "{name} {action}");
                let saved = store.get_all_memories();
                if action != "approve" {
                    assert_eq!(saved, [original]);
                } else {
                    match name {
                        "memory_reinforce" => {
                            assert_eq!(saved[0].hit_count, original.hit_count + 1)
                        }
                        "memory_forget" => assert!(saved.is_empty()),
                        "memory_log" => assert_eq!(saved, [original]),
                        _ => assert_eq!(saved[0].content, "synthetic note"),
                    }
                }
                if name == "memory_log" {
                    let log = gestu_storage::DailyMemoryLogStore::new(settings.clone());
                    assert_eq!(log.get_all().len(), usize::from(action == "approve"));
                }
                settings.set_tool_enabled(name, true);
                settings.set_memory_writes_enabled(true);
            }
        }
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn workflows_memory_metadata_and_notes_are_explicit() {
        let tmp = tempfile_dir("metadata");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let reg = ToolRegistry::new(
            Arc::new(test_tool_context(settings.clone(), tmp.clone())),
            crate::all_builtin_tools(),
        );
        for name in ["memory_store", "memory_learn"] {
            let args = json!({"key":name,"content":format!("{name} prefers tea"),"source":"explicit request"});
            settings.set_memory_writes_enabled(false);
            assert!(!reg.invoke_by_name(name, args.clone()).await.succeeded);
            settings.set_memory_writes_enabled(true);
            let output = crate::tests::approve_memory(&settings, &tmp, name, args).await;
            let result: Value = serde_json::from_str(&output.content).unwrap();
            assert_eq!(result["entry"]["source"], "explicit request");
            for bad in [
                json!({"source":false}),
                json!({"source":"two\nlines"}),
                json!({"category":"unknown"}),
            ] {
                let mut args = bad;
                args["key"] = json!(name);
                args["content"] = json!("changed");
                assert!(!reg.invoke_by_name(name, args).await.succeeded);
            }
        }
        let saved = MemoryStore::new(settings).get_all_memories();
        assert_eq!(saved.len(), 2);
        assert!(
            saved
                .iter()
                .all(|m| m.content == format!("{} prefers tea", m.key)
                    && m.source.as_deref() == Some("explicit request"))
        );
        let duplicate = reg
            .invoke_by_name(
                "memory_store",
                json!({
                    "key":"memory_store", "content":"memory_store prefers tea"
                }),
            )
            .await;
        assert!(duplicate.succeeded);
        let result: Value = serde_json::from_str(&duplicate.content).unwrap();
        assert_eq!(result["unchanged"], true);
        assert_eq!(reg.context.memory_store.get_all_memories(), saved);
        assert!(
            reg.invoke_by_name("update_notes", json!({"content":"plan"}))
                .await
                .succeeded
        );
        for invalid in [
            json!({"notes":"a","content":"b"}),
            json!({"content":false}),
            json!({"content":"x".repeat(4001)}),
        ] {
            assert!(!reg.invoke_by_name("update_notes", invalid).await.succeeded);
            assert_eq!(*reg.context.pinned_notes.lock().unwrap(), "plan");
        }
        assert!(
            reg.invoke_by_name("update_notes", json!({"content":""}))
                .await
                .succeeded
        );
        assert!(reg.context.pinned_notes.lock().unwrap().is_empty());
        std::fs::remove_dir_all(tmp).unwrap();
    }

    const REMINDER: &str = "Remind me to pick up keys in 30 minutes";

    fn reminder_args() -> Value {
        let due = chrono::Utc::now() + chrono::Duration::minutes(30);
        json!({"text":REMINDER, "due_at":due.to_rfc3339()})
    }

    #[tokio::test]
    async fn commitment_policy_blocks_unattended_workers_and_missing_host_even_with_full_access() {
        use gestu_storage::models::CommitmentBasis;
        let tmp = tempfile_dir("commitment-policy");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        let gates = Arc::new(ConsentGates::new(settings.clone(), None));
        for full in [false, true] {
            settings.set_full_access_mode(full);
            assert_eq!(crate::gates::is_effective_full_access(&settings), full);
            for (unattended, worker) in [(false, false), (true, false), (true, true)] {
                let mut ctx = test_tool_context(settings.clone(), tmp.clone());
                ctx.unattended = unattended;
                ctx.gates = unattended.then(|| gates.clone());
                ctx.subagent_mode = worker.then(|| "worktree".into());
                let row = ctx
                    .commitment_store
                    .add("keep", 1, CommitmentBasis::UserRequest);
                let before = ctx.commitment_store.list();
                let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
                for (name, args) in [
                    ("create_commitment", reminder_args()),
                    ("complete_commitment", json!({"id":row.id})),
                ] {
                    assert!(!reg.tool_schemas().iter().any(|s| s.name == name));
                    assert!(!reg.catalog_sections_for(true).0.unwrap().contains(name));
                    assert_eq!(
                        reg.discovery("find_tools", &json!({"query":name}))["total"],
                        0
                    );
                    assert_eq!(
                        reg.discovery("load_tools", &json!({"names":[name]}))["success"],
                        false
                    );
                    assert!(!reg.invoke_by_name(name, args.clone()).await.succeeded);
                    let direct = crate::turn::with_user_text(
                        Some(REMINDER.into()),
                        builtin_arc(&reg, name).execute(args, &reg.context),
                    )
                    .await;
                    assert_eq!(direct["success"], false);
                }
                assert_eq!(gates.action.pending_count(), 0);
                assert_eq!(reg.context.commitment_store.list(), before);
            }
        }
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn commitment_task_paths_keep_notifications_separate_from_background_jobs() {
        let tmp = tempfile_dir("commitment-task");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        settings.set_full_access_mode(true);
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        ctx.unattended = true;
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        let mut job = json!({"description":"check cache","prompt":"check cache","execute_at":reminder_args()["due_at"]});
        job["mode"] = json!("notify_only");
        assert!(
            !reg.invoke_by_name("schedule_task", job.clone())
                .await
                .succeeded
        );
        assert!(reg.context.task_store.list_tasks().is_empty());
        job["mode"] = json!("agent_run");
        assert!(
            reg.invoke_by_name("schedule_task", job.clone())
                .await
                .succeeded
        );
        let before = reg.context.task_store.list_tasks();
        let mut reminder = reg.context.commitment_store.add(
            "keep",
            1,
            gestu_storage::models::CommitmentBasis::UserRequest,
        );
        reminder.linked_task_id = Some(before[0].id.clone());
        reg.context.settings.put_string(
            gestu_storage::settings::KEY_COMMITMENTS,
            &json!([reminder]).to_string(),
        );
        for id in [&reminder.id, &before[0].id] {
            job["task_id"] = json!(id);
            job["description"] = json!("changed");
            assert!(
                !reg.invoke_by_name("schedule_task", job.clone())
                    .await
                    .succeeded
            );
            assert!(
                !reg.invoke_by_name("cancel_task", json!({"task_id":id}))
                    .await
                    .succeeded
            );
        }
        assert_eq!(reg.context.task_store.list_tasks(), before);
        assert_eq!(reg.context.commitment_store.list(), [reminder]);
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn commitment_one_per_turn_after_decline_and_approval() {
        let tmp = tempfile_dir("commitment-limit");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        let gates = Arc::new(ConsentGates::new(settings, None));
        ctx.gates = Some(gates.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        crate::turn::with_user_text(Some(REMINDER.into()), async {
            for (allow, success) in [(false, false), (true, true), (true, false)] {
                let mut notices = gates.action.subscribe();
                notices.borrow_and_update();
                let call = reg.invoke_by_name("create_commitment", reminder_args());
                tokio::pin!(call);
                tokio::select! {
                    result = &mut call => {
                        assert!(allow && !success && !result.succeeded);
                        continue;
                    }
                    note = notices.changed() => note.unwrap(),
                }
                assert!(
                    gates
                        .action
                        .respond(gates.action.current_pending().unwrap().id, allow)
                );
                assert_eq!(call.await.succeeded, success);
            }
        })
        .await;
        assert_eq!(reg.context.commitment_store.list().len(), 1);
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn commitment_requires_current_request_matching_time_and_exact_open_id() {
        let tmp = tempfile_dir("commitment-request");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        let gates = Arc::new(ConsentGates::new(settings.clone(), None));
        ctx.gates = Some(gates.clone());
        let row = ctx.commitment_store.add(
            "keep",
            1,
            gestu_storage::models::CommitmentBasis::UserRequest,
        );
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        let mut wrong_time = reminder_args();
        wrong_time["due_at"] =
            json!((chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339());
        let mut forged_quote = reminder_args();
        forged_quote["quote"] = json!("different");
        let mut forged_basis = reminder_args();
        forged_basis["basis"] = json!("promise");
        for (turn, args) in [
            (None, reminder_args()),
            (Some("unrelated".into()), reminder_args()),
            (Some(format!("Do not {REMINDER}")), reminder_args()),
            (Some(format!("If possible, {REMINDER}")), reminder_args()),
            (Some(format!("{REMINDER}?")), reminder_args()),
            (Some(REMINDER.into()), wrong_time),
            (Some(REMINDER.into()), forged_quote),
            (Some(REMINDER.into()), forged_basis),
            (
                Some(REMINDER.into()),
                json!({"text":REMINDER,"due_at":"2000-01-01T00:00:00Z"}),
            ),
            (
                Some(REMINDER.into()),
                json!({"text":REMINDER,"due_at":"2030-01-01"}),
            ),
        ] {
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                crate::turn::with_user_text(turn, reg.invoke_by_name("create_commitment", args)),
            )
            .await
            .expect("invalid request prompted for confirmation");
            assert!(!result.succeeded);
        }
        for args in [
            json!({"id":format!(" {} ",row.id)}),
            json!({"id":row.id,"status":"cancelled"}),
            json!({"id":true}),
        ] {
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                reg.invoke_by_name("complete_commitment", args),
            )
            .await
            .expect("invalid id prompted for confirmation");
            assert!(!result.succeeded);
        }
        assert_eq!(reg.context.commitment_store.list(), [row]);
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn commitment_settings_are_live_for_discovery_and_approvals() {
        let tmp = tempfile_dir("commitment-live");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        let gates = Arc::new(ConsentGates::new(settings.clone(), None));
        ctx.gates = Some(gates.clone());
        let row = ctx.commitment_store.add(
            "keep",
            1,
            gestu_storage::models::CommitmentBasis::UserRequest,
        );
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        let visible = |name| reg.tool_schemas().iter().any(|s| s.name == name);
        settings.set_tool_enabled("list_tasks", false);
        assert!(!visible("list_commitments"));
        assert!(
            !reg.invoke_by_name("list_commitments", json!({}))
                .await
                .succeeded
        );
        settings.set_tool_enabled("list_tasks", true);
        settings.set_scheduling_enabled(false);
        assert!(visible("list_commitments"));
        settings.set_scheduling_enabled(true);
        for (name, related, args) in [
            ("create_commitment", "schedule_task", reminder_args()),
            ("complete_commitment", "cancel_task", json!({"id":row.id})),
        ] {
            for toggle in [name, related, "scheduling", "commitments"] {
                let set = |enabled| match toggle {
                    "scheduling" => settings.set_scheduling_enabled(enabled),
                    "commitments" => settings.set_commitments_enabled(enabled),
                    id => settings.set_tool_enabled(id, enabled),
                };
                assert!(visible(name));
                let mut notices = gates.action.subscribe();
                notices.borrow_and_update();
                let call = crate::turn::with_user_text(
                    Some(REMINDER.into()),
                    reg.invoke_by_name(name, args.clone()),
                );
                tokio::pin!(call);
                tokio::select! {
                    _ = &mut call => panic!("approval bypassed"),
                    note = notices.changed()=>note.unwrap(),
                }
                let request = gates.action.current_pending().unwrap();
                set(false);
                assert!(!visible(name));
                assert!(gates.action.respond(request.id, true));
                assert!(!call.await.succeeded);
                set(true);
            }
        }
        assert_eq!(reg.context.commitment_store.list(), [row]);
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn workflows_commitments_require_consent_and_filter_after_reload() {
        let tmp = tempfile_dir("commitments");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        settings.set_full_access_mode(true);
        let gates = Arc::new(ConsentGates::new(settings.clone(), None));
        ctx.gates = Some(gates.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        let mut id = String::new();
        for name in ["create_commitment", "complete_commitment"] {
            for approve in [false, true] {
                let args = if name == "create_commitment" {
                    reminder_args()
                } else {
                    json!({"id":id})
                };
                let mut notices = gates.action.subscribe();
                notices.borrow_and_update();
                let call = crate::turn::with_user_text(
                    Some(REMINDER.into()),
                    reg.invoke_by_name(name, args),
                );
                tokio::pin!(call);
                tokio::select! {
                    _ = &mut call => panic!("commitment write bypassed consent"),
                    note = notices.changed() => note.unwrap(),
                }
                let request = gates.action.current_pending().unwrap();
                assert!(request.target_name.contains("pick up keys"));
                assert!(request.target_name.contains(&request.details[0].1));
                assert!(gates.action.respond(request.id, approve));
                let result = call.await;
                assert_eq!(result.succeeded, approve);
                let reopened = CommitmentStore::new(settings.clone());
                if id.is_empty() && !approve {
                    assert!(reopened.list().is_empty());
                } else if id.is_empty() {
                    let body: Value = serde_json::from_str(&result.content).unwrap();
                    id = body["commitment_id"].as_str().unwrap().to_string();
                    assert_eq!(id, reopened.list()[0].id);
                } else {
                    assert_eq!(
                        reopened
                            .list()
                            .iter()
                            .filter(|c| c.status == gestu_storage::models::CommitmentStatus::Open)
                            .count(),
                        if approve { 0 } else { 1 }
                    );
                }
            }
        }
        for (status, n) in [
            ("all", 1),
            ("open", 0),
            ("DONE", 1),
            ("cancelled", 0),
            ("expired", 0),
        ] {
            let result = reg
                .invoke_by_name("list_commitments", json!({"status":status}))
                .await;
            let body: Value = serde_json::from_str(&result.content).unwrap();
            assert_eq!(body["commitments"].as_array().unwrap().len(), n);
            assert_eq!(body["open_count"], 0);
        }
        assert!(
            !reg.invoke_by_name("list_commitments", json!({"status":"missing"}))
                .await
                .succeeded
        );
        assert!(
            !reg.invoke_by_name("complete_commitment", json!({"id":id}))
                .await
                .succeeded
        );
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn workflows_recheck_permissions_while_approval_is_pending() {
        use gestu_storage::models::SharedFolderConfig;
        let tmp = tempfile_dir("revoked");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        let gates = Arc::new(ConsentGates::new(settings.clone(), None));
        ctx.gates = Some(gates.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        let file = tmp.join("keep.txt");
        std::fs::write(&file, "keep").unwrap();
        for (name, args) in [
            ("create_commitment", reminder_args()),
            ("fs_write", json!({"path":"keep.txt","content":"modified"})),
            (
                "fs_edit",
                json!({"path":"keep.txt","old":"keep","new":"bad"}),
            ),
        ] {
            settings.set_shared_folders(&[SharedFolderConfig {
                path: tmp.display().to_string(),
                read_only: false,
            }]);
            let mut notices = gates.action.subscribe();
            notices.borrow_and_update();
            let call =
                crate::turn::with_user_text(Some(REMINDER.into()), reg.invoke_by_name(name, args));
            tokio::pin!(call);
            tokio::select! {
                _ = &mut call => panic!("write bypassed consent"),
                note = notices.changed()=>note.unwrap(),
            }
            if name == "create_commitment" {
                settings.set_tool_enabled(name, false);
            } else {
                settings.set_shared_folders(&[SharedFolderConfig {
                    path: tmp.display().to_string(),
                    read_only: true,
                }]);
            }
            let request = gates.action.current_pending().unwrap();
            assert!(gates.action.respond(request.id, true));
            assert!(!call.await.succeeded);
            assert!(reg.context.commitment_store.list().is_empty());
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
        }
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn workflows_single_file_search_resumes_by_line_in_read_only_scope() {
        use gestu_storage::models::SharedFolderConfig;
        let tmp = tempfile_dir("search-file");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings.set_shared_folders(&[SharedFolderConfig {
            path: tmp.display().to_string(),
            read_only: true,
        }]);
        let reg = ToolRegistry::new(
            Arc::new(test_tool_context(settings.clone(), tmp.clone())),
            crate::all_builtin_tools(),
        );
        std::fs::write(
            tmp.join("one.txt"),
            format!(
                "skip\n{}CAFÉ.*\nCafé alone\ncafé.* final\n",
                "🌍".repeat(350)
            ),
        )
        .unwrap();
        std::fs::write(tmp.join("bad.txt"), [0xfe, 0xff]).unwrap();
        let mut args = json!({"path":"one.txt","query":"café.*","offset":0,"limit":1});
        let first = reg.invoke_by_name("fs_search", args.clone()).await;
        assert!(first.succeeded, "{}", first.content);
        let page: Value = serde_json::from_str(&first.content).unwrap();
        assert_eq!(page["count"], 1);
        assert_eq!(page["matches"][0]["line"], 2);
        assert_eq!(page["matches"][0]["truncated"], true);
        let snippet = page["matches"][0]["text"].as_str().unwrap();
        assert!(snippet.contains("CAFÉ.*") && snippet.chars().count() <= 300);
        assert_eq!(page["next_offset"], 3);
        args["offset"] = page["next_offset"].clone();
        let last = reg.invoke_by_name("fs_search", args.clone()).await;
        let page: Value = serde_json::from_str(&last.content).unwrap();
        assert_eq!(page["matches"][0]["line"], 4);
        assert_eq!(page["truncated"], false);
        assert!(page.get("next_offset").is_none());
        let regex_single = reg
            .invoke_by_name(
                "fs_search",
                json!({"path":"one.txt","pattern":r"café\.\*","regex":true,"max_results":10}),
            )
            .await;
        assert!(regex_single.succeeded, "{}", regex_single.content);
        let regex_page: Value = serde_json::from_str(&regex_single.content).unwrap();
        assert_eq!(regex_page["count"], 2);
        for (key, value) in [
            ("path", json!("../one.txt")),
            ("path", json!(".")),
            ("path", json!("bad.txt")),
            ("path", json!(false)),
            ("offset", json!(-1)),
            ("limit", json!(0)),
            ("query", json!("x".repeat(513))),
            ("query", json!("a\nb")),
            ("regex", json!("yes")),
        ] {
            let mut invalid = args.clone();
            invalid[key] = value;
            assert!(!reg.invoke_by_name("fs_search", invalid).await.succeeded);
        }
        assert!(
            !reg.invoke_by_name(
                "fs_search",
                json!({"path":"one.txt","query":"[unclosed","regex":true}),
            )
            .await
            .succeeded
        );
        settings.set_shared_folders(&[]);
        assert!(!reg.invoke_by_name("fs_search", args).await.succeeded);
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn workflows_files_refuse_accidental_overwrites_and_omitted_replacements() {
        use gestu_storage::models::SharedFolderConfig;
        let tmp = tempfile_dir("file-guards");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings.set_shared_folders(&[SharedFolderConfig {
            path: tmp.display().to_string(),
            read_only: false,
        }]);
        let reg = ToolRegistry::new(
            Arc::new(test_tool_context(settings.clone(), tmp.clone())),
            crate::all_builtin_tools(),
        );
        let file = tmp.join("keep.txt");
        std::fs::write(&file, "keep").unwrap();
        for (name, mut args) in [
            ("fs_write", json!({"content":"bad","overwrite":false})),
            ("fs_write", json!({"content":"bad","overwrite":"invalid"})),
            ("fs_edit", json!({"old":"keep"})),
            ("fs_edit", json!({"edits":[{"old":"keep"}]})),
            ("fs_edit", json!({"old":"keep","new":false})),
            (
                "fs_edit",
                json!({"old":"keep","new":"bad","replace_all":"true"}),
            ),
            ("fs_read", json!({"offset":-1})),
            ("fs_read", json!({"limit":0})),
        ] {
            args["path"] = json!("keep.txt");
            assert!(
                !reg.invoke_by_name(name, args.clone()).await.succeeded,
                "{name} {args}"
            );
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
        }
        assert!(
            reg.invoke_by_name("fs_read", json!({"path":"keep.txt","offset":u64::MAX}))
                .await
                .succeeded
        );
        assert!(
            reg.invoke_by_name("fs_edit", json!({"path":"keep.txt","old":"keep","new":""}))
                .await
                .succeeded
        );
        assert!(std::fs::read(&file).unwrap().is_empty());
        assert!(
            reg.invoke_by_name(
                "fs_write",
                json!({"path":"new.txt","content":"ok","overwrite":false})
            )
            .await
            .succeeded
        );
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn parity_planning_rejects_silent_mutations_and_reopens_state() {
        let tmp = tempfile_dir("planning");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let reopen = || {
            ToolRegistry::new(
                Arc::new(test_tool_context(settings.clone(), tmp.clone())),
                crate::all_builtin_tools(),
            )
        };
        let reg = reopen();
        let learn = json!({"key":"test","content":"prefers paper","category":"PREFERENCE"});
        settings.set_memory_writes_enabled(false);
        assert!(
            !reg.invoke_by_name("memory_learn", learn.clone())
                .await
                .succeeded
        );
        settings.set_memory_writes_enabled(true);
        assert!(
            crate::tests::approve_memory(&settings, &tmp, "memory_learn", learn)
                .await
                .succeeded
        );
        assert!(
            reg.invoke_by_name("update_notes", json!({"notes":"keep"}))
                .await
                .succeeded
        );
        assert!(
            !reg.invoke_by_name("update_notes", json!({}))
                .await
                .succeeded
        );
        assert_eq!(*reg.context.pinned_notes.lock().unwrap(), "keep");
        assert!(
            reg.invoke_by_name("update_notes", json!({"notes":""}))
                .await
                .succeeded
        );
        let bad = reg
            .invoke_by_name("create_commitment", json!({"text":"test","due_at":"oops"}))
            .await;
        assert!(!bad.succeeded && reg.context.commitment_store.list().is_empty());
        let unhosted = crate::turn::with_user_text(
            Some(REMINDER.into()),
            reg.invoke_by_name("create_commitment", reminder_args()),
        )
        .await;
        assert!(!unhosted.succeeded);
        assert!(reopen().context.commitment_store.list().is_empty());
        assert!(
            crate::tests::approve_memory(&settings, &tmp, "memory_forget", json!({"key":"test"}))
                .await
                .succeeded
        );
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn parity_file_write_requires_content_and_honors_read_only_roots() {
        use gestu_storage::models::SharedFolderConfig;
        let tmp = tempfile_dir("export");
        std::fs::write(tmp.join("note.txt"), "original").unwrap();
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let reg = ToolRegistry::new(
            Arc::new(test_tool_context(settings.clone(), tmp.clone())),
            crate::all_builtin_tools(),
        );
        let folder = |read_only| SharedFolderConfig {
            path: tmp.display().to_string(),
            read_only,
        };
        settings.set_shared_folders(&[folder(true)]);
        assert!(
            reg.invoke_by_name("fs_read", json!({"path":"note.txt"}))
                .await
                .content
                .contains("original")
        );
        assert!(
            !reg.invoke_by_name("fs_write", json!({"path":"note.txt","content":"changed"}))
                .await
                .succeeded
        );
        settings.set_shared_folders(&[folder(false)]);
        assert!(
            !reg.invoke_by_name("fs_write", json!({"path":"note.txt"}))
                .await
                .succeeded
        );
        assert_eq!(
            std::fs::read_to_string(tmp.join("note.txt")).unwrap(),
            "original"
        );
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        let gates = Arc::new(ConsentGates::new(settings, None));
        ctx.gates = Some(gates.clone());
        let gated = reg.with_context_keeping_shared_folders(ctx);
        for approve in [false, true] {
            let mut notices = gates.action.subscribe();
            // The cloned receiver can still have the previous response pending.
            notices.borrow_and_update();
            let write =
                gated.invoke_by_name("fs_write", json!({"path":"note.txt","content":"export"}));
            tokio::pin!(write);
            tokio::select! {
                _ = &mut write => panic!("write bypassed consent"),
                note = notices.changed() => note.unwrap(),
            }
            let request = gates.action.current_pending().unwrap();
            assert_eq!(
                std::fs::read_to_string(tmp.join("note.txt")).unwrap(),
                "original"
            );
            assert!(gates.action.respond(request.id, approve));
            assert_eq!(write.await.succeeded, approve);
        }
        assert_eq!(
            std::fs::read_to_string(tmp.join("note.txt")).unwrap(),
            "export"
        );
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[tokio::test]
    async fn parity_invalid_uid_never_wraps_or_reaches_account_lookup() {
        let tmp = tempfile_dir("mail");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        // An approval host must be present to reach UID validation for Trash.
        let mut ctx = test_tool_context(settings.clone(), tmp.clone());
        ctx.gates = Some(Arc::new(crate::gates::ConsentGates::new(settings, None)));
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());
        for tool in ["read_email", "delete_email"] {
            for uid in [0, 4_294_967_297u64] {
                let result = reg.invoke_by_name(tool, json!({"uid":uid})).await;
                assert!(
                    !result.succeeded && result.content.contains("uid"),
                    "{}",
                    result.content
                );
            }
        }
        std::fs::remove_dir_all(tmp).unwrap();
    }

    fn builtin_arc<'a>(reg: &'a ToolRegistry, id: &str) -> &'a Arc<dyn Tool> {
        reg.builtin.iter().find(|t| t.id() == id).expect(id)
    }

    /// F3a: two registries derived via `with_context` with different workspace dirs each
    /// resolve fs-relative paths against their own root, while isolating the result store
    /// and sharing the non-fs builtin tool instances.
    #[tokio::test]
    async fn with_context_registries_each_report_their_own_root() {
        let tmp = tempfile_dir("f3a_roots");
        let root_a = tmp.join("root_a");
        let root_b = tmp.join("root_b");
        std::fs::create_dir_all(&root_a).unwrap();
        std::fs::create_dir_all(&root_b).unwrap();
        std::fs::write(root_a.join("alpha_marker.txt"), "a").unwrap();
        std::fs::write(root_b.join("beta_marker.txt"), "b").unwrap();

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let base_ctx = test_tool_context(settings.clone(), tmp.join("base_ws"));
        let base = ToolRegistry::new(Arc::new(base_ctx), crate::all_builtin_tools());

        let reg_a = base.with_context(test_tool_context(settings.clone(), root_a.clone()));
        let reg_b = base.with_context(test_tool_context(settings, root_b.clone()));

        assert_eq!(reg_a.context.workspace_dir, root_a);
        assert_eq!(reg_b.context.workspace_dir, root_b);

        // Keep non-fs builtins but isolate spill storage by context.
        assert!(!std::ptr::eq(reg_a.result_store(), reg_b.result_store()));
        assert!(Arc::ptr_eq(
            builtin_arc(&reg_a, "execute_shell_command"),
            builtin_arc(&base, "execute_shell_command"),
        ));
        // The fs tools are deliberately re-instantiated (root-bound wrappers).
        assert!(!Arc::ptr_eq(
            builtin_arc(&reg_a, "fs_list"),
            builtin_arc(&base, "fs_list"),
        ));

        let list_a = reg_a
            .invoke_by_name("fs_list", json!({ "path": "." }))
            .await;
        assert!(list_a.succeeded, "fs_list A failed: {}", list_a.content);
        assert!(
            list_a.content.contains("alpha_marker.txt")
                && !list_a.content.contains("beta_marker.txt"),
            "A registry listed the wrong root: {}",
            list_a.content
        );

        let list_b = reg_b
            .invoke_by_name("fs_list", json!({ "path": "." }))
            .await;
        assert!(list_b.succeeded, "fs_list B failed: {}", list_b.content);
        assert!(
            list_b.content.contains("beta_marker.txt")
                && !list_b.content.contains("alpha_marker.txt"),
            "B registry listed the wrong root: {}",
            list_b.content
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn local_tool_schemas_defer_non_core_builtins_and_load_on_demand() {
        let tmp = tempfile_dir("local_schemas");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_tool_context(settings, tmp.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());

        let remote_schemas = reg.tool_schemas_for(false);
        let local_schemas = reg.tool_schemas_for(true);

        assert!(
            remote_schemas.len() > 30,
            "remote should expose full builtin set, got {}",
            remote_schemas.len()
        );
        assert!(
            local_schemas.len() <= LOCAL_CORE_BUILTIN_TOOLS.len() + 2,
            "local should expose compact core + find_tools/load_tools, got {}",
            local_schemas.len()
        );
        assert!(local_schemas.iter().any(|s| s.name == "find_tools"));
        assert!(local_schemas.iter().any(|s| s.name == "load_tools"));
        for core_browser in [
            "browser_navigate",
            "browser_snapshot",
            "browser_click",
            "browser_type",
            "browser_scroll",
        ] {
            assert!(
                local_schemas.iter().any(|s| s.name == core_browser),
                "core interactive browser tool `{core_browser}` must be preloaded for local models"
            );
        }
        let shell_core_idx = LOCAL_CORE_BUILTIN_TOOLS
            .iter()
            .position(|&id| id == "execute_shell_command")
            .expect("execute_shell_command in LOCAL_CORE_BUILTIN_TOOLS");
        for core_desktop in DESKTOP_PRIORITY_TOOL_ORDER {
            let desktop_core_idx = LOCAL_CORE_BUILTIN_TOOLS
                .iter()
                .position(|id| id == core_desktop)
                .unwrap_or_else(|| {
                    panic!("core desktop OS tool `{core_desktop}` missing from LOCAL_CORE_BUILTIN_TOOLS")
                });
            assert!(
                desktop_core_idx < shell_core_idx,
                "core desktop tool `{core_desktop}` (idx {desktop_core_idx}) must appear before execute_shell_command (idx {shell_core_idx})"
            );
            assert!(
                local_schemas.iter().any(|s| s.name == *core_desktop),
                "core desktop OS tool `{core_desktop}` must be preloaded for local models"
            );
        }
        assert!(!local_schemas.iter().any(|s| s.name == "fs_write"));

        let res = reg
            .invoke_by_name("load_tools", json!({ "names": ["fs_write"] }))
            .await;
        assert!(res.succeeded, "load_tools failed: {}", res.content);

        let local_after = reg.tool_schemas_for(true);
        assert!(
            local_after.iter().any(|s| s.name == "fs_write"),
            "loaded deferred builtin should appear on subsequent local schema lookup"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn catalog_sections_keep_verbose_mcp_descriptions_compact() {
        let tmp = tempfile_dir("compact_catalog");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_tool_context(settings, tmp.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), Vec::new());

        let huge_desc = format!(
            "First summary line explaining the tool cleanly.\n\n{}",
            "Long multi-paragraph API tutorial and examples. ".repeat(80)
        );
        let dynamic: Vec<Arc<DynamicTool>> = (0..12)
            .map(|i| {
                let id = format!("mcp_demo_tool_{i}");
                Arc::new(DynamicTool {
                    server: None,
                    id: id.clone(),
                    server_name: "DemoServer".into(),
                    schema: ToolSchema {
                        name: id,
                        description: huge_desc.clone(),
                        parameters: json!({ "type": "object" }),
                    },
                    require_confirmation: false,
                    read_only_hint: false,
                    destructive_hint: false,
                    runner: Arc::new(|_| Box::pin(async { json!({ "success": true }) })),
                })
            })
            .collect();
        reg.set_mcp_tools(dynamic);

        let (remote_cat, _) = reg.catalog_sections_for(false);
        let remote_cat = remote_cat.expect("remote catalog present");
        assert!(
            remote_cat.len() < 2_500,
            "remote catalog should summarize long descriptions, got {} bytes",
            remote_cat.len()
        );
        assert!(!remote_cat.contains("Long multi-paragraph API tutorial"));

        let (local_cat, local_loaded) = reg.catalog_sections_for(true);
        let local_cat = local_cat.expect("local catalog present");
        assert!(local_loaded.is_none());
        assert!(
            local_cat.len() < 500,
            "local catalog should group by server compactly, got {} bytes",
            local_cat.len()
        );
        assert!(local_cat.contains("**DemoServer**"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn execute_tool_rejects_malformed_json_arguments() {
        let tmp = tempfile_dir("bad_json_args");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_tool_context(settings, tmp.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());

        let out = reg
            .execute_tool(&ToolCallRecord {
                id: "call_bad".into(),
                name: "calculate".into(),
                arguments: "{not valid json".into(),
                thought_signature: None,
                responses_reasoning_items: None,
            })
            .await;
        assert!(!out.succeeded);
        assert!(out.content.contains("Invalid JSON arguments"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn memory_writes_toggle_off_blocks_writes_even_in_full_access_while_keeping_reads() {
        let tmp = tempfile_dir("mem_writes_toggle");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings.set_memory_enabled(true);
        settings.set_full_access_mode(true);
        settings.set_memory_writes_enabled(false);
        let ctx = test_tool_context(settings.clone(), tmp.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());

        let schema_names: HashSet<String> =
            reg.tool_schemas().into_iter().map(|s| s.name).collect();
        for blocked in [
            "memory_store",
            "memory_learn",
            "memory_log",
            "memory_reinforce",
            "memory_forget",
            "promote_learning",
            "update_soul",
        ] {
            assert!(
                !schema_names.contains(blocked),
                "expected {blocked} hidden when memory_writes_enabled is false"
            );
        }
        assert!(schema_names.contains("memory_recall"));
        assert!(schema_names.contains("memory_search"));

        let out = reg
            .execute_tool(&ToolCallRecord {
                id: "call_mem_write".into(),
                name: "memory_store".into(),
                arguments: r#"{"key":"pref","content":"should not save"}"#.into(),
                thought_signature: None,
                responses_reasoning_items: None,
            })
            .await;
        assert!(!out.succeeded);
        assert!(out.content.contains("policy_denied"));

        // Toggling back on restores write tools immediately.
        settings.set_memory_writes_enabled(true);
        let restored: HashSet<String> = reg.tool_schemas().into_iter().map(|s| s.name).collect();
        assert!(restored.contains("memory_store"));
        assert!(restored.contains("memory_log"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn desktop_harness_profile_prioritizes_observe_act_and_defers_shell() {
        let tmp = tempfile_dir("desktop_harness_profile");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_tool_context(settings, tmp.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());

        let schemas = reg.desktop_harness_tool_schemas();
        let via_profile = reg.tool_schemas_for_profile(ToolProfile::DesktopHarness);
        let names: Vec<String> = schemas.iter().map(|s| s.name.clone()).collect();
        let profile_names: Vec<String> = via_profile.iter().map(|s| s.name.clone()).collect();
        assert_eq!(names, profile_names);

        assert_eq!(
            names.first().map(String::as_str),
            Some("desktop_observe"),
            "desktop_observe must be first in DesktopHarness profile, got {names:?}"
        );
        assert_eq!(
            names.get(1).map(String::as_str),
            Some("desktop_act"),
            "desktop_act must be second in DesktopHarness profile, got {names:?}"
        );
        assert!(
            names.iter().any(|n| n == "desktop_list_apps"),
            "DesktopHarness profile must include `desktop_list_apps`, got {names:?}"
        );
        assert_eq!(
            reg.builtin_effect("desktop_list_apps"),
            Some(ToolEffect::ReadOnly)
        );
        for required in DESKTOP_PRIORITY_TOOL_ORDER {
            assert!(
                names.iter().any(|n| n == required),
                "DesktopHarness profile missing `{required}`"
            );
        }
        for helper in ["read_result", "calculate", "find_tools", "load_tools"] {
            assert!(
                names.iter().any(|n| n == helper),
                "DesktopHarness profile missing helper `{helper}`"
            );
        }
        assert!(
            !names.iter().any(|n| n == "execute_shell_command"),
            "execute_shell_command must be excluded/deferred in DesktopHarness profile, got {names:?}"
        );
        assert!(
            !names.iter().any(|n| n == "fs_write"),
            "fs_write must be deferred in DesktopHarness profile"
        );
        assert!(
            names.len() <= 22,
            "DesktopHarness profile should stay lean (~18-21 tools), got {}: {names:?}",
            names.len()
        );

        // Explicitly loading `execute_shell_command` via `load_tools` makes it available on demand.
        let loaded = reg
            .invoke_by_name("load_tools", json!({ "names": ["execute_shell_command"] }))
            .await;
        assert!(loaded.succeeded, "load_tools failed: {}", loaded.content);
        let after_load: Vec<String> = reg
            .desktop_harness_tool_schemas()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(
            after_load.iter().any(|n| n == "execute_shell_command"),
            "execute_shell_command should appear in DesktopHarness after explicit load_tools"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn compact_tool_schema_strips_empty_required_and_keeps_schemas_lean() {
        let mut synthetic = ToolSchema {
            name: "demo_tool".into(),
            description: "  Compact demo tool.  ".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "nested": {
                        "type": "object",
                        "properties": {},
                        "required": []
                    }
                },
                "required": []
            }),
        };
        compact_tool_schema(&mut synthetic);
        assert_eq!(synthetic.description, "Compact demo tool.");
        assert!(synthetic.parameters.get("required").is_none());
        assert!(synthetic.parameters["properties"]["nested"].get("required").is_none());
        // Preserve `"properties": {}` for cross-provider (Anthropic/OpenAI/vLLM) compatibility.
        assert!(synthetic.parameters["properties"]["nested"]["properties"].is_object());

        let tmp = tempfile_dir("schema_lean");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_tool_context(settings, tmp.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());

        let to_json_len = |list: &[ToolSchema]| -> usize {
            let arr: Vec<Value> = list
                .iter()
                .map(|s| {
                    json!({
                        "name": s.name,
                        "description": s.description,
                        "parameters": s.parameters,
                    })
                })
                .collect();
            serde_json::to_string(&arr).unwrap().len()
        };

        let full = reg.tool_schemas_for(false);
        let local = reg.tool_schemas_for(true);
        let harness = reg.desktop_harness_tool_schemas();

        // All essential tools remain available in full chat/voice profiles.
        for must_keep in [
            "search_emails",
            "read_email",
            "web_search",
            "execute_shell_command",
            "desktop_observe",
            "desktop_act",
            "desktop_ui_tree",
        ] {
            assert!(
                full.iter().any(|s| s.name == must_keep),
                "essential tool '{must_keep}' must never be removed from full schemas"
            );
        }

        // Zero schemas returned by ToolRegistry emit redundant empty `"required": []`.
        for list in [&full, &local, &harness] {
            for s in list {
                assert!(
                    !s.parameters
                        .get("required")
                        .and_then(Value::as_array)
                        .is_some_and(Vec::is_empty),
                    "tool '{}' emitted redundant empty required array",
                    s.name
                );
            }
        }

        let full_bytes = to_json_len(&full);
        let local_bytes = to_json_len(&local);
        let harness_bytes = to_json_len(&harness);
        println!(
            "Schema bytes: full_visible({})={} B, local_core({})={} B, desktop_harness({})={} B",
            full.len(),
            full_bytes,
            local.len(),
            local_bytes,
            harness.len(),
            harness_bytes
        );
        assert!(full_bytes < 55_000, "full schemas regressed to {full_bytes} B");
        assert!(local_bytes < 35_000, "local_core schemas regressed to {local_bytes} B");
        assert!(harness_bytes < 20_000, "desktop_harness schemas regressed to {harness_bytes} B");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn is_write_tool_gates_both_world_and_local_state_but_not_read_only() {
        let tmp = tempfile_dir("is_write_tool_tightened");
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let ctx = test_tool_context(settings, tmp.clone());
        let reg = ToolRegistry::new(Arc::new(ctx), crate::all_builtin_tools());

        // World tools must be classified as write tools.
        for world_tool in [
            "fs_write",
            "fs_edit",
            "fs_delete",
            "execute_shell_command",
            "desktop_clipboard_write",
            "desktop_launch_app",
            "subagent_spawn",
        ] {
            assert!(
                reg.is_write_tool(world_tool),
                "World tool '{world_tool}' must be classified as write"
            );
        }

        // LocalState tools must also be classified as write tools so Dry-Run Mode intercepts them.
        for local_state_tool in [
            "todo_write",
            "memory_store",
            "memory_learn",
            "memory_reinforce",
            "memory_forget",
            "memory_log",
            "update_notes",
            "team_send_message",
            "team_task_create",
            "team_task_claim",
            "team_task_update",
        ] {
            assert!(
                reg.is_write_tool(local_state_tool),
                "LocalState tool '{local_state_tool}' must be classified as write"
            );
        }

        // ReadOnly tools must pass through unblocked.
        for read_only_tool in [
            "fs_list",
            "fs_read",
            "fs_stat",
            "desktop_list_windows",
            "desktop_clipboard_read",
            "memory_recall",
            "get_current_time",
        ] {
            assert!(
                !reg.is_write_tool(read_only_tool),
                "ReadOnly tool '{read_only_tool}' must NOT be classified as write"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn local_tool_intent_router_and_sticky_registry_preserve_prefix_stability() {
        let available: HashSet<&str> = [
            "check_email",
            "get_email_status",
            "search_emails",
            "read_email",
            "schedule_task",
            "list_tasks",
            "cancel_task",
            "create_commitment",
            "web_search",
        ]
        .into_iter()
        .collect();
        let baseline: HashSet<&str> = ["web_search"].into_iter().collect();

        // Unread count routes to get_email_status and excludes check_email so watermarks stay intact.
        let status = LocalToolIntentRouter::select_intent_tool_ids(
            "how many unread emails do I have?",
            &available,
            &baseline,
            MAX_LOCAL_INTENT_TOOLS,
        );
        assert_eq!(status, vec!["get_email_status".to_string()]);

        // Sticky registry keeps Turn-1 tools verbatim on Turn-2 non-matching follow-up.
        let mut sticky = LocalStickyToolRegistry::with_capacity(2);
        let t1 = sticky.merge_sticky_intent_tools(
            "conv-1",
            "remind me to call Alex",
            &available,
            &baseline,
            2,
        );
        assert_eq!(
            t1,
            vec!["schedule_task".to_string(), "list_tasks".to_string()]
        );
        let t2 = sticky.merge_sticky_intent_tools(
            "conv-1",
            "thanks, sounds good",
            &available,
            &baseline,
            2,
        );
        assert_eq!(t2, t1);
    }
}
