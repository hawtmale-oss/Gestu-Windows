use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash as _, Hasher as _};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use chrono::Utc;
use gestu_crypto::{DpapiSettings, SettingsStore, get_or_create_db_key};
use gestu_llm::catalog::{ServiceDef, all_services, service_by_id};
use gestu_llm::engine::{
    ChatTurnEngine, ProviderCandidate, ToolExecutionOutput, ToolExecutor, TurnEvent, TurnOptions,
    TurnParams, TurnStats,
};
use gestu_llm::local_llama::{KvCacheQuant, LlamaLaunchConfig, LocalLlamaEngine, LocalModelEntry};
use gestu_llm::local_models::LocalModelFormat;
use gestu_llm::pricing::estimate_cost_usd;
use gestu_llm::pro::{FreeManagedCloudManager, ProKeyProvisioner, ProManager};
use gestu_llm::prompt::{
    ChatPromptRuntimeContext, ChatSystemPromptParams, SystemPromptVariant, build_chat_system_prompt,
};
use gestu_llm::stream::{LlmError, ServiceCredentials};
use gestu_storage::email::EmailAccountStore;
use gestu_storage::models::{
    Attachment, ChatMessage, ChatRole, Conversation, ConversationFolder, CreatedFile,
    LocalEngineLaunchConfig, McpServerConfig, MemoryCategory, MessagePart, Project, ResponseStat,
    ReviewAnnotation, SafetyPreset, ServiceInstance, SharedFolderConfig, ThemeMode,
    ToolCallRecord, WorkTask, WorkTaskStatus, Worktree, WorktreeStatus,
};
use gestu_storage::settings::AppSettings;
use gestu_storage::{
    CommitmentStore, ConversationStore, HeartbeatStore, MemoryStore, RunLedgerStore, TaskStore,
    TrustLedgerStore,
};
use gestu_tools::all_builtin_tools;
use gestu_tools::dispatch::{DispatchScope, ScopedExecutor};
use gestu_tools::gates::{ConsentGates, DestructiveActionType};
use gestu_tools::git;
use gestu_tools::mcp::manager::{McpServerManager, McpServerStatus};
use gestu_tools::mcp::presets::{
    PopularMcpServer, import_claude_desktop_config, popular_mcp_servers,
};
use gestu_tools::powershell::default_documents_gestu_workspace;
use gestu_tools::registry::{ToolContext, ToolRegistry};
use gestu_tools::skills::SkillManager;
use gestu_win::debug_server::{DebugBridge, DesktopDebugServer};
use gestu_win::diagnostics::DiagnosticsLogBuffer;
use gestu_win::host::{WindowGeometry, WindowsHost};
use gestu_win::hotkey::GlobalHotkey;
use gestu_win::job_object::WindowsJobObject;
use gestu_win::registry::{is_start_with_windows, set_start_with_windows};
use gestu_win::scheduler::{
    ScheduledDispatchFn, SchedulerDeps, WEBHOOK_PORT_FILENAME, spawn_scheduler_with_db,
};
use gestu_win::single_instance::{SingleInstanceGuard, SingleInstanceOutcome, acquire_or_activate};
use gestu_win::stt::{SttEvent, WindowsStt};
use gestu_win::tray::{SystemTrayController, TrayAction, show_windows_toast_if_unfocused};
use gestu_win::tts::WindowsTts;
use gestu_win::updater::UpdateCheckResult;
use image::codecs::jpeg::JpegEncoder;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::theme::{GestuPalette, palette_for};
use crate::turn_runtime::{
    ActiveRuntimeRef, ActiveStreamingFlag, ActiveStringSlot, TurnRuntime, TurnRuntimeRegistry,
    lock_recover, read_recover, write_recover,
};
use crate::ui::dynamic_ui::DynamicUiStore;
use crate::ui::harness::{HarnessEntryRole, HarnessSandboxMode, HarnessWorkspaceState};
use crate::ui::onboarding::OnboardingDraft;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppRoute {
    Chat,
    Today,
    Studio,
    Harness,
    Ledger,
    Projects,
    Settings,
}

impl AppRoute {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Today => "today",
            Self::Studio => "studio",
            Self::Harness => "harness",
            Self::Ledger => "ledger",
            Self::Projects => "projects",
            Self::Settings => "settings",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "chat" => Some(Self::Chat),
            "today" => Some(Self::Today),
            "studio" => Some(Self::Studio),
            "harness" => Some(Self::Harness),
            "ledger" => Some(Self::Ledger),
            "projects" => Some(Self::Projects),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSection {
    General,
    Theme,
    Services,
    LocalAi,
    Agent,
    Voice,
    Tools,
    Integrations,
    Skills,
    Developer,
}

impl SettingsSection {
    pub const ALL: &'static [(Self, &'static str)] = &[
        (Self::General, "General"),
        (Self::Theme, "Theme & Canvas"),
        (Self::Services, "Services"),
        (Self::LocalAi, "Local AI"),
        (Self::Agent, "Agent, Soul & Memory"),
        (Self::Voice, "Voice & Audio"),
        (Self::Tools, "Tools & Permissions"),
        (Self::Integrations, "Integrations"),
        (Self::Skills, "Skills"),
        (Self::Developer, "Developer & Diagnostics"),
    ];
}

#[derive(Debug, Clone)]
pub enum UiNotification {
    Refresh,
    Navigate(AppRoute),
    ThemeChanged,
    WindowActivate,
    NewChat,
    ShowOnboarding,
    Quit,
    StatusMessage(String),
    OpenLocalModels,
    OpenPlans,
    AddApiProvider,
    EditApiProvider(String),
    FreeSetupFinished(Result<(), String>),
    SurveyFinished(Result<Option<String>, String>),
    DictationText(String),
    #[allow(dead_code)]
    PrefillDraft(String),
    /// Opens a web page in the default browser (e.g. Pro checkout).
    OpenUrl(String),
    /// S4: Design Mode picked an element in the built-in browser pane.
    /// Payload is the pick JSON (`{selector, outerHTML, text, rect}`);
    /// parsing/formatting lives in `browser_pane` (pure, tested there).
    BrowserPick(String),
    /// S4: the built-in browser pane committed a navigation to this URL
    /// (host-side, page-load-finished). Shell syncs the per-project URL
    /// map and the address bar from it.
    BrowserUrlChanged(String),
    /// Popped-out `Gestu Browser` window was closed via its titlebar `X`.
    BrowserClosed,
    /// Built-in browser tabs or isolated user profiles changed (tab added/switched/closed/title
    /// updated, or profile created/switched/purged).
    BrowserTabsChanged,
    /// Debug server: open a native folder dialog through `dialogs::run`, as a button would.
    DebugOpenDialog,
}

#[derive(Debug, Clone)]
pub struct QuotaLockoutInfo {
    pub is_free_tier: bool,
    pub resets_at: Option<i64>,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct TelemetrySnapshot {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_hit_tokens: i64,
    pub tok_per_sec: f64,
    pub elapsed_ms: i64,
    pub estimated_cost_usd: Option<f64>,
}

pub fn local_llama_config_from_settings(
    cfg: &LocalEngineLaunchConfig,
    data_dir: &Path,
) -> LlamaLaunchConfig {
    let norm = cfg.normalized();
    LlamaLaunchConfig {
        context_tokens: norm.ctx_size.max(0) as u32,
        auto_context: norm.ctx_size == 0,
        gpu_layers: norm.gpu_layers,
        cpu_fallback: true,
        threads: norm.threads.max(0) as u32,
        max_output_tokens: 0,
        flash_attention: norm.flash_attn,
        kv_cache_quant: KvCacheQuant::from_str_lossy(&norm.kv_cache_quant),
        kv_cache_in_ram: norm.kv_cache_in_ram,
        moe_cpu_layers: norm.moe_cpu_layers,
        ram_cache_mb: norm.ram_cache_mb.max(0) as u32,
        cache_reuse_tokens: norm.cache_reuse.max(0) as u32,
        vram_headroom_mb: norm.vram_headroom_mb.max(0) as u32,
        vision_projector_enabled: true,
        idle_unload_minutes: norm.idle_unload_minutes.max(0) as u32,
        server_executable_path: norm.server_exe_path,
        external_server_url: norm.external_url,
        external_server_api_key: norm.external_api_key,
        share_on_lan: norm.share_on_lan,
        lan_api_key: norm.lan_api_key,
        models_dir: Some(data_dir.join("models")),
        extra_model_dirs: norm.model_folders.iter().map(PathBuf::from).collect(),
        extra_args: Vec::new(),
        reuse_existing_server: true,
    }
    .normalized()
}

pub fn extract_created_file_from_tool_output(content: &str) -> Option<CreatedFile> {
    let val: Value = serde_json::from_str(content.trim()).ok()?;
    if let Some(cf) = val.get("created_file").and_then(Value::as_object) {
        let path = cf.get("path")?.as_str()?.trim().to_string();
        if !path.is_empty() {
            let size_bytes = cf.get("size_bytes").and_then(Value::as_i64).unwrap_or(0);
            return Some(CreatedFile { path, size_bytes });
        }
    }
    // Also recognize document creation tools (`doc_create_xlsx`, `doc_create_docx`, `doc_pdf`
    // create / fill_form / merge) that return `{ "success": true, "path": "...", "bytes": N }`.
    if val.get("success").and_then(Value::as_bool) == Some(true)
        && let Some(bytes) = val.get("bytes").and_then(Value::as_i64)
        && let Some(path) = val.get("path").and_then(Value::as_str).map(str::trim)
        && !path.is_empty()
    {
        return Some(CreatedFile {
            path: path.to_string(),
            size_bytes: bytes,
        });
    }
    None
}

/// Resolves Gestu's workspace directory, honoring `GESTU_WORKSPACE` first so isolated test runs
/// never touch `%USERPROFILE%\Documents\Gestu`.
pub fn resolved_gestu_workspace() -> PathBuf {
    resolve_gestu_workspace_with_override(std::env::var_os("GESTU_WORKSPACE").as_deref())
}

fn resolve_gestu_workspace_with_override(override_dir: Option<&std::ffi::OsStr>) -> PathBuf {
    if let Some(raw) = override_dir {
        let path = PathBuf::from(raw);
        if !path.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(&path);
            return path;
        }
    }
    default_documents_gestu_workspace()
}

/// Clones a template [`ToolContext`] (the global registry's context) overriding only the
/// workspace root and conversation id. Every other field — settings, stores, gates,
/// http client, pinned notes, job attach — is shared with the template, so a registry
/// built from the result via `ToolRegistry::with_context` shares the global builtin
/// tools, MCP manager state, and result store instead of rebuilding them.
fn tool_context_for_root(
    template: &ToolContext,
    root: PathBuf,
    conversation_id: Option<String>,
) -> ToolContext {
    ToolContext {
        settings: template.settings.clone(),
        data_dir: template.data_dir.clone(),
        workspace_dir: root,
        conversation_id,
        unattended: template.unattended,
        pinned_notes: Arc::clone(&template.pinned_notes),
        http_client: template.http_client.clone(),
        memory_store: Arc::clone(&template.memory_store),
        task_store: Arc::clone(&template.task_store),
        commitment_store: Arc::clone(&template.commitment_store),
        trust_ledger: Arc::clone(&template.trust_ledger),
        gates: template.gates.clone(),
        attach_child_pid: template.attach_child_pid.clone(),
        subagent_mode: template.subagent_mode.clone(),
        browser_profile: template.browser_profile.clone(),
    }
}

/// Builds a [`ResponseStat`] from a completed turn's aggregated [`TurnStats`].
pub fn response_stat_from_turn(
    used_service_id: &str,
    used_model_id: &str,
    stats: &TurnStats,
    timestamp_epoch_ms: i64,
) -> ResponseStat {
    ResponseStat {
        service_id: used_service_id.to_string(),
        model_id: used_model_id.to_string(),
        input_tokens: stats.input_tokens,
        output_tokens: stats.output_tokens,
        duration_ms: stats.total_elapsed_ms,
        timestamp_epoch_ms,
        cache_hit_tokens: stats.cache_hit_tokens,
        cache_miss_tokens: stats.cache_miss_tokens,
        context_tokens_used: stats.context_tokens_used,
        tokens_per_second: (stats.tok_per_sec > 0.0).then_some(stats.tok_per_sec),
    }
}

/// Persists the in-memory `pinned_notes` mutex into SQLCipher for `conv_id`.
pub fn persist_pinned_notes(db: &ConversationStore, conv_id: &str, notes_slot: &Mutex<String>) {
    if conv_id.trim().is_empty() {
        return;
    }
    let notes = lock_recover(&notes_slot).clone();
    let _ = db.set_pinned_notes(conv_id, &notes);
}

/// Persists `prev_conv_id`'s pinned notes (if any) and loads `next_conv_id`'s notes from SQLCipher
/// into `notes_slot`, guaranteeing per-conversation scratchpad isolation.
pub fn sync_pinned_notes_on_switch(
    db: &ConversationStore,
    notes_slot: &Mutex<String>,
    prev_conv_id: Option<&str>,
    next_conv_id: &str,
) {
    if let Some(prev) = prev_conv_id
        && !prev.trim().is_empty()
        && prev != next_conv_id
    {
        persist_pinned_notes(db, prev, notes_slot);
    }
    let loaded = db.get_pinned_notes(next_conv_id).unwrap_or_default();
    *lock_recover(&notes_slot) = loaded;
}

const COMPACTION_CHECKPOINTS_FILE: &str = "compaction_checkpoints.json";

fn load_compaction_checkpoints(
    data_dir: &std::path::Path,
) -> HashMap<String, gestu_llm::compaction::CompactionCheckpoint> {
    let path = data_dir.join(COMPACTION_CHECKPOINTS_FILE);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return HashMap::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn persist_compaction_checkpoints(
    data_dir: &std::path::Path,
    map: &HashMap<String, gestu_llm::compaction::CompactionCheckpoint>,
) {
    let path = data_dir.join(COMPACTION_CHECKPOINTS_FILE);
    let tmp = data_dir.join("compaction_checkpoints.json.tmp");
    match serde_json::to_vec(map) {
        Ok(bytes) => {
            if std::fs::write(&tmp, &bytes).is_ok() {
                if std::fs::rename(&tmp, &path).is_err() {
                    if let Err(e) = std::fs::write(&path, &bytes) {
                        tracing::warn!(error = %e, "failed to write compaction checkpoints");
                    }
                    let _ = std::fs::remove_file(&tmp);
                }
            } else if let Err(e) = std::fs::write(&path, &bytes) {
                tracing::warn!(error = %e, "failed to persist compaction checkpoints");
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to serialize compaction checkpoints");
        }
    }
}

/// Canonical UI fence category recognized in assistant markdown replies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractedUiKind {
    GestuUi,
    GestuWidget,
    GestuArt,
}

/// One extracted fenced code block with truncation and auto-detection metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedFencedBlock {
    pub content: String,
    pub lang: String,
    pub closed: bool,
    pub auto_detected: bool,
}

/// Normalizes a fence info string (taking the first whitespace token, lowercased) into a
/// canonical built-in UI fence kind when it matches any supported alias.
pub fn classify_ui_fence_lang(info: &str) -> Option<ExtractedUiKind> {
    let token = info
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| matches!(c, '`' | '~' | ',' | ';'))
        .to_ascii_lowercase();
    match token.as_str() {
        "gestu-ui" | "gestu_ui" | "gestuui" | "interactive-ui" | "interactive_ui" => {
            Some(ExtractedUiKind::GestuUi)
        }
        "gestu-widget" | "gestu_widget" | "live-widget" | "live_widget" => {
            Some(ExtractedUiKind::GestuWidget)
        }
        "gestu-art" | "gestu_art" => Some(ExtractedUiKind::GestuArt),
        _ => None,
    }
}

/// Strips an outer wrapping markdown code fence (` ``` `, ` ```` `, `~~~`, etc., `\n` or `\r\n`)
/// if a model accidentally nested a fence inside a `gestu-ui` or `gestu-widget` block.
pub(crate) fn strip_wrapping_fence(s: &str) -> &str {
    let mut cur = s.trim();
    for _ in 0..2 {
        let Some(first_ch) = cur.chars().next() else {
            break;
        };
        if first_ch != '`' && first_ch != '~' {
            break;
        }
        let open_len = cur.chars().take_while(|&c| c == first_ch).count();
        if open_len < 3 {
            break;
        }
        let after_open = &cur[open_len..];
        let Some(nl_pos) = after_open.find('\n') else {
            break;
        };
        let info = after_open[..nl_pos].trim_end_matches('\r');
        if first_ch == '`' && info.contains('`') {
            break;
        }
        let mut inner = &after_open[nl_pos + 1..];
        let trimmed_end = inner.trim_end();
        if let Some(last_line_start) = trimmed_end.rfind('\n').map(|i| i + 1).or(Some(0)) {
            let last_line = trimmed_end[last_line_start..].trim();
            let close_len = last_line.chars().take_while(|&c| c == first_ch).count();
            if close_len >= open_len && last_line[close_len..].trim().is_empty() {
                inner = trimmed_end[..last_line_start].trim_end_matches(['\r', '\n']);
            }
        }
        cur = inner.trim();
    }
    cur
}

fn looks_like_widget_spec(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') || trimmed.contains("<script") {
        return false;
    }
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) {
        if obj.contains_key("children")
            || obj.contains_key("type")
            || obj.contains_key("component")
            || obj.contains_key("kind")
            || obj.contains_key("node")
        {
            return false;
        }
        let has_inputs = obj
            .get("inputs")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty() && arr.iter().any(Value::is_object));
        let has_outputs = obj
            .get("outputs")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty());
        let has_chart = obj.get("chart").is_some_and(Value::is_object);
        let has_ask = obj
            .get("ask")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty());
        return (has_inputs && (has_outputs || has_chart || has_ask))
            || (has_outputs && has_chart);
    }
    // Truncated or slightly malformed widget spec JSON inside a mislabeled ```json block.
    trimmed.contains("\"inputs\"")
        && (trimmed.contains("\"outputs\"") || trimmed.contains("\"chart\""))
        && !trimmed.contains("\"children\"")
        && !trimmed.contains("\"type\":\"card\"")
        && !trimmed.contains("\"type\": \"card\"")
        && !trimmed.contains("\"type\":\"column\"")
        && !trimmed.contains("\"type\": \"column\"")
}

fn value_looks_like_gestu_ui(val: &Value) -> bool {
    match val {
        Value::Object(obj) => {
            if let Some(t) = obj
                .get("type")
                .or_else(|| obj.get("component"))
                .or_else(|| obj.get("kind"))
                .and_then(Value::as_str)
            {
                let lower = t.trim().to_ascii_lowercase();
                return match lower.as_str() {
                    "column" | "row" | "card" | "box" | "vstack" | "hstack" | "grid" => {
                        obj.contains_key("children") || obj.contains_key("title")
                    }
                    "choice" | "radio_group" => obj.contains_key("options"),
                    "chip_group" => obj.contains_key("chips"),
                    "tabs" => obj.contains_key("tabs"),
                    "accordion" => obj.contains_key("children") && obj.contains_key("title"),
                    "table" => {
                        (obj.contains_key("headers") || obj.contains_key("columns"))
                            && obj.contains_key("rows")
                    }
                    "chart" => {
                        (obj.contains_key("labels") && obj.contains_key("values"))
                            || obj.contains_key("data")
                    }
                    "alert" => obj.contains_key("message") && obj.contains_key("severity"),
                    "list" => obj.contains_key("items"),
                    "stat" => obj.contains_key("label") && obj.contains_key("value"),
                    "button" => obj.contains_key("label") && obj.contains_key("action"),
                    "slider" => obj.contains_key("min") && obj.contains_key("max"),
                    "select" => obj.contains_key("options") && obj.contains_key("id"),
                    "text_input" => {
                        obj.contains_key("id")
                            && (obj.contains_key("placeholder") || obj.contains_key("label"))
                    }
                    "checkbox" | "switch" => {
                        obj.contains_key("id")
                            && obj.contains_key("label")
                            && obj.contains_key("checked")
                    }
                    "countdown" => obj.contains_key("seconds"),
                    "progress" => obj.contains_key("value") && obj.contains_key("label"),
                    _ => false,
                };
            }
            for wrapper in ["components", "children"] {
                if let Some(arr) = obj.get(wrapper).and_then(Value::as_array)
                    && arr.first().is_some_and(value_looks_like_gestu_ui)
                {
                    return true;
                }
            }
            for wrapper in ["ui", "card"] {
                if let Some(inner) = obj.get(wrapper)
                    && value_looks_like_gestu_ui(inner)
                {
                    return true;
                }
            }
            false
        }
        Value::Array(arr) => arr.first().is_some_and(value_looks_like_gestu_ui),
        _ => false,
    }
}

fn looks_like_gestu_ui_json(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || (!trimmed.starts_with('{') && !trimmed.starts_with('[')) {
        return false;
    }
    if looks_like_widget_spec(trimmed) {
        return false;
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return value_looks_like_gestu_ui(&val);
    }
    // Check NDJSON (first non-empty line).
    if let Some(first_line) = trimmed.lines().map(str::trim).find(|l| !l.is_empty())
        && first_line.len() < trimmed.len()
        && let Ok(val) = serde_json::from_str::<Value>(first_line)
        && value_looks_like_gestu_ui(&val)
    {
        return true;
    }
    // Lenient structural heuristic for malformed/truncated Gestu-UI JSON in ```json fences
    // (e.g. missing closing bracket or stray quote on a local model's choice card).
    let has_type_key = trimmed.contains("\"type\"") || trimmed.contains("\"component\"");
    if !has_type_key {
        return false;
    }
    let has_ui_type = [
        "\"column\"",
        "\"row\"",
        "\"card\"",
        "\"vstack\"",
        "\"hstack\"",
        "\"grid\"",
        "\"choice\"",
        "\"chip_group\"",
        "\"radio_group\"",
        "\"text_input\"",
        "\"accordion\"",
        "\"tabs\"",
        "\"countdown\"",
    ]
    .iter()
    .any(|tok| trimmed.contains(tok));
    let has_ui_prop = [
        "\"children\"",
        "\"options\"",
        "\"confirmLabel\"",
        "\"collectFrom\"",
        "\"placeholder\"",
        "\"headers\"",
        "\"severity\"",
        "\"chips\"",
        "\"tabs\"",
        "\"items\"",
    ]
    .iter()
    .any(|tok| trimmed.contains(tok));
    has_ui_type && has_ui_prop
}

fn looks_like_gestu_widget_html(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("gestu.state(")
        || lower.contains("gestu.send(")
        || lower.contains("gestu.ask(")
        || lower.contains("data-bind=")
}

fn classify_extracted_block(
    target_lang: &str,
    target_kind: Option<ExtractedUiKind>,
    block_lang: &str,
    body: &str,
) -> Option<bool> {
    if let Some(kind) = target_kind {
        if classify_ui_fence_lang(block_lang) == Some(kind) {
            return Some(false);
        }
        let lower_lang = block_lang.to_ascii_lowercase();
        if matches!(lower_lang.as_str(), "" | "json" | "jsonc" | "json5" | "ndjson") {
            let unwrapped = strip_wrapping_fence(body);
            match kind {
                ExtractedUiKind::GestuWidget if looks_like_widget_spec(unwrapped) => {
                    return Some(true);
                }
                ExtractedUiKind::GestuUi if looks_like_gestu_ui_json(unwrapped) => {
                    return Some(true);
                }
                _ => {}
            }
        } else if matches!(lower_lang.as_str(), "html" | "htm" | "xhtml")
            && kind == ExtractedUiKind::GestuWidget
            && looks_like_gestu_widget_html(body)
        {
            return Some(true);
        }
        None
    } else if block_lang.eq_ignore_ascii_case(target_lang) {
        Some(false)
    } else {
        None
    }
}

/// Extracts fenced code blocks matching `target_lang` (including UI aliases, mislabeled
/// `json`/`html` UI blocks, nested 4+ backtick / tilde fences, and EOF-unclosed truncated blocks).
pub fn extract_fenced_blocks_detailed(
    markdown: &str,
    target_lang: &str,
) -> Vec<ExtractedFencedBlock> {
    struct OpenFence {
        ch: char,
        len: usize,
        lang: String,
        buf: String,
    }

    let target_kind = classify_ui_fence_lang(target_lang);
    let mut blocks = Vec::new();
    let mut open: Option<OpenFence> = None;

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if let Some(ref mut cur) = open {
            let close_count = trimmed.chars().take_while(|&c| c == cur.ch).count();
            if close_count >= cur.len && trimmed[close_count..].trim().is_empty() {
                let finished = open.take().unwrap();
                if let Some(auto_detected) = classify_extracted_block(
                    target_lang,
                    target_kind,
                    &finished.lang,
                    &finished.buf,
                ) {
                    blocks.push(ExtractedFencedBlock {
                        content: finished.buf,
                        lang: finished.lang,
                        closed: true,
                        auto_detected,
                    });
                }
            } else {
                cur.buf.push_str(line);
                cur.buf.push('\n');
            }
        } else if let Some(ch) = trimmed.chars().next()
            && (ch == '`' || ch == '~')
        {
            let count = trimmed.chars().take_while(|&c| c == ch).count();
            if count >= 3 {
                let info = trimmed[count..].trim();
                // CommonMark forbids backticks in a backtick fence info string (guards inline code).
                if ch == '`' && info.contains('`') {
                    continue;
                }
                let lang = info
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_matches(|c: char| matches!(c, '`' | '~' | ',' | ';'))
                    .to_ascii_lowercase();
                open = Some(OpenFence {
                    ch,
                    len: count,
                    lang,
                    buf: String::new(),
                });
            }
        }
    }

    // Capture EOF-unclosed fence (e.g. truncated by max_tokens) so callers can diagnose truncation.
    if let Some(unclosed) = open
        && !unclosed.buf.trim().is_empty()
        && let Some(auto_detected) =
            classify_extracted_block(target_lang, target_kind, &unclosed.lang, &unclosed.buf)
    {
        blocks.push(ExtractedFencedBlock {
            content: unclosed.buf,
            lang: unclosed.lang,
            closed: false,
            auto_detected,
        });
    }

    blocks
}

/// Extracts fenced code blocks matching `target_lang` (case-insensitive, plus UI aliases and
/// mislabeled UI `json`/`html` auto-detection) from markdown text.
pub fn extract_fenced_blocks(markdown: &str, target_lang: &str) -> Vec<String> {
    extract_fenced_blocks_detailed(markdown, target_lang)
        .into_iter()
        .map(|b| b.content)
        .collect()
}

/// Validates one extracted `gestu-ui` block and returns a concrete, actionable diagnostic for the
/// model's next turn (or `None` when clean).
pub(crate) fn diagnose_gestu_ui_block(block: &ExtractedFencedBlock) -> Option<String> {
    let unwrapped = strip_wrapping_fence(&block.content).trim();
    let parsed = crate::ui::dynamic_ui::parse_gestu_ui(unwrapped);
    if parsed.is_some() {
        let mut notes = Vec::new();
        if !block.closed {
            notes.push(
                "- A `gestu-ui` block was missing its closing ``` fence (truncated at EOF). Always close every ```gestu-ui fence.".to_string(),
            );
        }
        if block.auto_detected {
            let used = if block.lang.is_empty() {
                "plain code fence".to_string()
            } else {
                format!("```{}", block.lang)
            };
            notes.push(format!(
                "- Used {used} instead of ```gestu-ui for an interactive UI card. Always use ```gestu-ui (never ```json)."
            ));
        }
        return (!notes.is_empty()).then(|| notes.join("\n"));
    }

    let mut msg = match serde_json::from_str::<Value>(unwrapped) {
        Err(err) => {
            if !block.closed {
                format!(
                    "- A `gestu-ui` block was truncated before its closing fence (unclosed fence at EOF) and failed JSON parsing at line {}, col {}: {err}. Keep the layout more compact so the closing ``` fence fits.",
                    err.line(),
                    err.column()
                )
            } else {
                format!(
                    "- A `gestu-ui` block failed JSON parsing at line {}, col {}: {err}.",
                    err.line(),
                    err.column()
                )
            }
        }
        Ok(val) => {
            if looks_like_widget_spec(unwrapped) {
                "- A `gestu-ui` block contained a `gestu-widget` calculator/chart spec (`inputs`/`outputs`/`chart`). Emit calculators and live charts inside a ```gestu-widget fence instead.".to_string()
            } else if let Some(node_type) = val.get("type").and_then(Value::as_str) {
                format!(
                    "- A `gestu-ui` block used unrecognized root node type `{node_type}`. Use a valid root container such as `column`, `row`, or `card`."
                )
            } else {
                "- A `gestu-ui` block contained valid JSON but lacked a recognized Gestu-UI root object (missing a `\"type\"` field such as `\"column\"` or `\"card\"`).".to_string()
            }
        }
    };
    if block.auto_detected {
        msg.push_str(" Always use ```gestu-ui (never ```json).");
    }
    Some(msg)
}

const MAX_FEEDBACK_CONVERSATIONS: usize = 64;
const MAX_FEEDBACK_BYTES_PER_CONV: usize = 2_000;

/// Bounded per-conversation one-shot feedback map keyed by `conv_id`.
/// Isolates UI/widget diagnostics across parallel conversations and evicts the oldest
/// conversation when more than [`MAX_FEEDBACK_CONVERSATIONS`] accumulate.
#[derive(Default)]
pub struct ConversationFeedbackMap {
    entries: HashMap<String, String>,
    order: VecDeque<String>,
}

impl ConversationFeedbackMap {
    pub fn append(&mut self, conv_id: &str, entry: &str) {
        let trimmed = entry.trim();
        if conv_id.is_empty() || trimmed.is_empty() {
            return;
        }
        if let Some(existing) = self.entries.get_mut(conv_id) {
            if !existing.contains(trimmed) {
                existing.push('\n');
                existing.push_str(trimmed);
                truncate_utf8(existing, MAX_FEEDBACK_BYTES_PER_CONV);
            }
            return;
        }
        while self.entries.len() >= MAX_FEEDBACK_CONVERSATIONS {
            let Some(oldest) = self.order.pop_front() else {
                self.entries.clear();
                break;
            };
            self.entries.remove(&oldest);
        }
        let mut s = trimmed.to_string();
        truncate_utf8(&mut s, MAX_FEEDBACK_BYTES_PER_CONV);
        self.entries.insert(conv_id.to_string(), s);
        self.order.push_back(conv_id.to_string());
    }

    pub fn take(&mut self, conv_id: &str) -> Option<String> {
        let val = self.entries.remove(conv_id);
        if val.is_some() {
            self.order.retain(|id| id != conv_id);
        }
        val
    }

    #[allow(dead_code)]
    pub fn clear(&mut self, conv_id: &str) {
        let _ = self.take(conv_id);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

fn truncate_utf8(s: &mut String, max_bytes: usize) {
    if s.len() > max_bytes {
        let mut cut = max_bytes;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
}

/// Resolves effective `(dynamic_ui, vector_art)` prompt flags.
/// Hands-free/live voice mode (`voice_mode == true`) disables interactive UI blocks so spoken
/// replies stay natural prose (regular text chat with `read_replies_aloud` has `voice_mode == false`
/// and keeps interactive UI unaffected).
fn chat_ui_flags(chat_ui: bool, voice_mode: bool, vector_art_setting: bool) -> (bool, bool) {
    let dynamic_ui = chat_ui && !voice_mode;
    let vector_art = dynamic_ui && vector_art_setting;
    (dynamic_ui, vector_art)
}

/// Silent startup update checks run at most once per 24h.
pub const UPDATE_CHECK_INTERVAL_MS: i64 = 86_400_000;

/// Whether a silent (startup/toggle-triggered) update check is due.
/// Pure so the gating table is unit-testable without network/controller.
pub fn update_check_due(
    enabled: bool,
    total_privacy: bool,
    last_check_ms: i64,
    now_ms: i64,
) -> bool {
    enabled && !total_privacy && now_ms.saturating_sub(last_check_ms) >= UPDATE_CHECK_INTERVAL_MS
}

pub const GEOMETRY_SAVE_DEBOUNCE: Duration = Duration::from_millis(400);
pub const STREAM_REFRESH_INTERVAL: Duration = Duration::from_millis(25);
pub const UNDO_DELETE_DURATION: Duration = Duration::from_secs(6);

#[derive(Debug, Clone)]
struct VersionSlot {
    versions: Vec<ChatMessage>,
    active: usize,
}

/// In-memory assistant message version store keyed by `(conversation_id, message_index)`.
#[derive(Debug, Default)]
pub struct MessageVersionStore {
    slots: HashMap<(String, usize), VersionSlot>,
}

impl MessageVersionStore {
    /// Ensure the original message at `index` is recorded as version 0 before regenerating.
    pub fn record_existing(&mut self, conv_id: &str, index: usize, msg: ChatMessage) {
        let entry = self
            .slots
            .entry((conv_id.to_string(), index))
            .or_insert_with(|| VersionSlot {
                versions: vec![msg.clone()],
                active: 0,
            });
        if entry.versions.is_empty() {
            entry.versions.push(msg);
            entry.active = 0;
        }
    }

    /// Append a newly generated assistant response and make it active.
    pub fn push_new_version(&mut self, conv_id: &str, index: usize, msg: ChatMessage) {
        let entry = self
            .slots
            .entry((conv_id.to_string(), index))
            .or_insert_with(|| VersionSlot {
                versions: Vec::new(),
                active: 0,
            });
        entry.versions.push(msg);
        entry.active = entry.versions.len().saturating_sub(1);
    }

    /// Move the active version by `delta` (`-1` or `+1`) and return the newly active message.
    pub fn switch(&mut self, conv_id: &str, index: usize, delta: isize) -> Option<ChatMessage> {
        let slot = self.slots.get_mut(&(conv_id.to_string(), index))?;
        if slot.versions.len() <= 1 {
            return None;
        }
        let len = slot.versions.len() as isize;
        let next = (slot.active as isize + delta).rem_euclid(len) as usize;
        slot.active = next;
        slot.versions.get(next).cloned()
    }

    /// Returns `(1-based active index, total versions)` when >1 version exists.
    pub fn info(&self, conv_id: &str, index: usize) -> Option<(usize, usize)> {
        let slot = self.slots.get(&(conv_id.to_string(), index))?;
        if slot.versions.len() > 1 {
            Some((slot.active + 1, slot.versions.len()))
        } else {
            None
        }
    }

    /// Discard any version slots at or after `from_index` (after truncation/edit).
    pub fn truncate_from(&mut self, conv_id: &str, from_index: usize) {
        self.slots
            .retain(|(cid, idx), _| cid != conv_id || *idx < from_index);
    }
}

/// Pure helper that builds a branched conversation cloned up to `up_to_inclusive`.
pub fn build_branched_conversation(
    source_title: &str,
    messages: &[ChatMessage],
    up_to_inclusive: usize,
) -> Option<Conversation> {
    if messages.is_empty() || up_to_inclusive >= messages.len() {
        return None;
    }
    let now = Utc::now().timestamp_millis();
    let cloned_msgs: Vec<_> = messages[..=up_to_inclusive]
        .iter()
        .map(|m| {
            let mut copy = m.clone();
            copy.id = Uuid::new_v4().to_string();
            copy.to_persisted()
        })
        .collect();
    let base = source_title.trim();
    let title = if base.is_empty() {
        "Branched Chat".to_string()
    } else if base.ends_with("(Branch)") {
        base.to_string()
    } else {
        format!("{base} (Branch)")
    };
    Some(Conversation {
        id: Uuid::new_v4().to_string(),
        messages: cloned_msgs,
        created_at: now,
        updated_at: now,
        title,
        r#type: Conversation::TYPE_CHAT.into(),
        shell_transcript: Vec::new(),
        pinned: false,
        folder_id: None,
        archived: false,
        pinned_notes: String::new(),
        project_id: None,
        worktree_id: None,
        work_task_id: None,
    })
}

#[derive(Debug, Clone)]
pub struct PendingUndoDelete {
    pub conversation: Conversation,
    pub was_current: bool,
    pub expires_at: Instant,
    pub token: u64,
}

fn geometry_approx_eq(a: WindowGeometry, b: WindowGeometry) -> bool {
    (a.x - b.x).abs() <= 0.5
        && (a.y - b.y).abs() <= 0.5
        && (a.width - b.width).abs() <= 0.5
        && (a.height - b.height).abs() <= 0.5
}

#[derive(Debug, Default)]
pub struct GeometryDebouncer {
    last_saved: Option<WindowGeometry>,
    pending: Option<WindowGeometry>,
    revision: u64,
}

impl GeometryDebouncer {
    pub fn seed_saved(&mut self, geom: WindowGeometry) {
        self.last_saved = Some(geom);
        self.pending = None;
    }

    /// Record an observed window geometry. Returns `Some(revision)` if a new
    /// debounced save timer should be armed, or `None` if nothing changed.
    pub fn record(&mut self, geom: WindowGeometry) -> Option<u64> {
        if self.pending.is_some_and(|p| geometry_approx_eq(p, geom)) {
            return None;
        }
        if self.last_saved.is_some_and(|s| geometry_approx_eq(s, geom)) {
            if self.pending.is_some() {
                self.pending = None;
                self.revision = self.revision.wrapping_add(1);
            }
            return None;
        }
        self.pending = Some(geom);
        self.revision = self.revision.wrapping_add(1);
        Some(self.revision)
    }

    /// Take the pending geometry if no newer change superseded `expected_revision`.
    pub fn take_if_revision(&mut self, expected_revision: u64) -> Option<WindowGeometry> {
        if self.revision != expected_revision {
            return None;
        }
        let geom = self.pending.take()?;
        self.last_saved = Some(geom);
        Some(geom)
    }

    /// Immediately flush any unsaved pending geometry (used on shutdown).
    pub fn flush(&mut self) -> Option<WindowGeometry> {
        let geom = self.pending.take()?;
        self.revision = self.revision.wrapping_add(1);
        self.last_saved = Some(geom);
        Some(geom)
    }
}

#[derive(Debug)]
pub struct StreamRefreshThrottler {
    interval: Duration,
    last_sent: Option<Instant>,
    pending: bool,
}

impl StreamRefreshThrottler {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            last_sent: None,
            pending: false,
        }
    }

    /// Record a streaming delta. Returns `true` if the UI should refresh
    /// immediately; otherwise marks a pending throttled flush.
    pub fn on_delta(&mut self, now: Instant) -> bool {
        match self.last_sent {
            None => {
                self.last_sent = Some(now);
                self.pending = false;
                true
            }
            Some(prev) if now.saturating_duration_since(prev) >= self.interval => {
                self.last_sent = Some(now);
                self.pending = false;
                true
            }
            Some(_) => {
                self.pending = true;
                false
            }
        }
    }

    pub fn next_flush_delay(&self, now: Instant) -> Option<Duration> {
        if !self.pending {
            return None;
        }
        let elapsed = self
            .last_sent
            .map(|prev| now.saturating_duration_since(prev))
            .unwrap_or(self.interval);
        Some(self.interval.saturating_sub(elapsed))
    }

    pub fn set_interval(&mut self, interval: Duration) {
        self.interval = interval;
    }

    pub fn mark_sent(&mut self, now: Instant) {
        self.last_sent = Some(now);
        self.pending = false;
    }

    pub fn take_pending(&mut self, now: Instant) -> bool {
        if self.pending {
            self.last_sent = Some(now);
            self.pending = false;
            true
        } else {
            false
        }
    }
}

/// Target of an explicit destructive browser profile purge awaiting inline user confirmation in UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserPurgeConfirmTarget {
    Profile(String),
    AllSubagents,
}

/// Transient UI state for creating or confirming destructive purges of built-in browser profiles.
#[derive(Debug, Clone, Default)]
pub struct BrowserProfileUiState {
    pub show_new_profile: bool,
    pub pending_purge: Option<BrowserPurgeConfirmTarget>,
    pub error: Option<String>,
}

pub struct AppController {
    pub runtime: tokio::runtime::Runtime,
    pub data_dir: PathBuf,
    pub settings: AppSettings,
    pub conversations_db: Arc<ConversationStore>,
    pub memory_store: Arc<MemoryStore>,
    pub task_store: Arc<TaskStore>,
    pub commitment_store: Arc<CommitmentStore>,
    pub run_ledger: Arc<RunLedgerStore>,
    pub trust_ledger: Arc<TrustLedgerStore>,
    pub heartbeat_store: Arc<HeartbeatStore>,
    pub gates: Arc<ConsentGates>,
    pub registry: Arc<ToolRegistry>,
    pub mcp_manager: Arc<McpServerManager>,
    pub pro_manager: Arc<ProManager>,
    pub free_cloud: Arc<FreeManagedCloudManager>,
    pub local_llama: Arc<LocalLlamaEngine>,
    pub(crate) local_slot: Arc<crate::local_slot::LocalSlot>,
    pub engine: Arc<ChatTurnEngine>,
    pub tts: Arc<WindowsTts>,
    pub stt: Arc<WindowsStt>,
    pub skills: Arc<SkillManager>,
    pub diagnostics: Arc<DiagnosticsLogBuffer>,
    pub email_store: Arc<EmailAccountStore>,
    pub harness: Arc<HarnessWorkspaceState>,
    pub _job_object: Option<Arc<WindowsJobObject>>,
    _single_instance: SingleInstanceGuard,
    _tray: Option<SystemTrayController>,
    _hotkey: Option<GlobalHotkey>,
    debug_server: Option<DesktopDebugServer>,
    pub debug_server_enabled: bool,
    shutdown_tx: watch::Sender<bool>,
    pub ui_tx: mpsc::UnboundedSender<UiNotification>,
    pub ui_rx: Mutex<Option<mpsc::UnboundedReceiver<UiNotification>>>,

    // Live UI/Chat State
    pub active_route: RwLock<AppRoute>,
    pub today_drawer_open: AtomicBool,
    pub home: crate::ui::home::HomeState,
    pub sidebar_collapsed: AtomicBool,
    pub active_settings_section: RwLock<SettingsSection>,
    /// Shared with the `Active*` legacy-field proxies below so they can
    /// resolve the active conversation's `TurnRuntime`. `Arc` wrapping
    /// keeps every existing `.read()`/`.write()` call site source-valid.
    pub current_conversation_id: Arc<RwLock<String>>,
    pub selected_folder_id: RwLock<Option<String>>,
    pub saved_conversations: RwLock<Arc<Vec<Conversation>>>,
    /// Residual singleton (S3 will own per-conversation views): still
    /// the ACTIVE conversation's message list. Turn-event forwarding
    /// appends here only when the turn's conversation is active;
    /// `chat.rs` needs no change. See `spawn_turn_from_history`.
    pub chat_messages: RwLock<Arc<Vec<ChatMessage>>>,
    pub pending_attachments: RwLock<Vec<Attachment>>,
    /// S1b: per-conversation turn runtimes (streaming guard, stream
    /// buffers, cancel sender, steering queue, pending-steering count,
    /// stream start stamp). Accessed via `runtime_for`/`active_runtime`.
    turn_runtimes: Arc<TurnRuntimeRegistry>,
    /// Legacy-field compatibility shims (S1b): these keep the exact
    /// field names/types the UI (`ui/chat.rs`, `ui/shell.rs`,
    /// `voice.rs`, `model_picker.rs`) reads — `load(...)` and
    /// read-then-clone access — but delegate to the ACTIVE
    /// conversation's `TurnRuntime`. New code must use
    /// `runtime_for(..)`/`active_runtime()` instead of these fields.
    pub is_streaming: ActiveStreamingFlag,
    pub stream_text: ActiveStringSlot,
    pub stream_reasoning: ActiveStringSlot,
    pub stream_status: ActiveStringSlot,
    pub last_telemetry: RwLock<Option<TelemetrySnapshot>>,
    pub quota_lockout: RwLock<Option<QuotaLockoutInfo>>,
    pub is_dictating: AtomicBool,
    /// Hands-free voice conversation in progress (see `voice.rs`).
    pub voice_mode: AtomicBool,
    pub speech_pack: crate::voice::SpeechPack,
    pub capture: crate::voice::VoiceCapture,
    pub dictation_generation: AtomicUsize,
    /// Consecutive silent STT restarts in hands-free voice mode (capped at 3).
    pub voice_silent_restarts: AtomicUsize,
    /// Latest live spoken narration or progress line shown in the Voice Card.
    pub voice_live_status: RwLock<String>,
    /// When true, collapses the Voice Card (and streaming voice update body) into a
    /// compact single-row bar so the user can read along with the full chat response.
    pub voice_card_collapsed: AtomicBool,
    pub dictation_partial: RwLock<String>,
    pub is_speaking_msg_id: RwLock<Option<String>>,
    /// Monotonic epoch bumped whenever speech starts or stops so in-flight narrator rewrites and
    /// playback loops abort instantaneously on Stop / barge-in / Escape.
    pub speech_epoch: watch::Sender<u64>,
    /// Parse/validation issues from the previous assistant `gestu-ui` layout, isolated per
    /// conversation ID (consumed on the next turn in that conversation).
    pub last_ui_issues: RwLock<ConversationFeedbackMap>,
    /// S30: latest conversation-store failure, rendered as a Chat banner.
    /// Separate from last_ui_issues (which feeds the LLM prompt).
    pub last_db_issue: RwLock<Option<String>>,
    /// Sanitizer findings or runtime script errors from the previous live widget, isolated per
    /// conversation ID (consumed on the next turn in that conversation).
    pub last_widget_report: RwLock<ConversationFeedbackMap>,
    tts_voices_cache: Arc<RwLock<Vec<String>>>,
    pub mcp_statuses: Arc<RwLock<HashMap<String, McpServerStatus>>>,
    geometry_debouncer: Mutex<GeometryDebouncer>,
    geometry_timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub message_versions: RwLock<MessageVersionStore>,
    pub pending_undo_delete: Mutex<Option<PendingUndoDelete>>,
    undo_token_seq: AtomicU64,
    pub dynamic_ui_store: Arc<Mutex<DynamicUiStore>>,
    image_cache: Mutex<HashMap<u64, Arc<gpui_kit::Image>>>,
    pinned_notes: Arc<std::sync::Mutex<String>>,
    pub composer_menu: RwLock<Option<crate::ui::composer::ComposerMenu>>,
    pub start_minimized: bool,
    /// S4: last browser URL per project id (in-memory only, v1);
    /// poison-recovering so a panicked holder never wedges the pane.
    /// `browser_url_for`/`set_browser_url` are the accessors.
    pub browser_url_by_project: RwLock<HashMap<String, String>>,
    /// S4: Design Mode armed in the built-in browser pane.
    pub browser_design_mode: AtomicBool,
    /// Inline UI state for browser profile creation and destructive purge confirmation.
    pub browser_profile_ui: Arc<std::sync::Mutex<BrowserProfileUiState>>,
    /// S8b: phone-pairing window + listener handle for status.
    /// Latest available-update result from a silent/manual check (badge source).
    pub update_available: Arc<RwLock<Option<UpdateCheckResult>>>,
    pub mobile_pairing: Arc<crate::mobile_server::MobilePairing>,
    /// S16: relay inbox poller running guard.
    pub relay_poller_running: std::sync::atomic::AtomicBool,
    pub(crate) relay_control: Arc<crate::relay_client::polling::Control>,
    /// S9d: ephemeral side-chat (quick ask, never persisted).
    pub side_chat: Arc<SideChatState>,
    /// Pre-turn workspace file checkpoints powering `/rewind`.
    pub turn_checkpoints: Mutex<Vec<TurnFileCheckpoint>>,
    /// Experimental Subscription Sign-Ins runtime state (Settings -> Developer & Diagnostics).
    pub exp_auth: Arc<crate::subscription_auth_flow::ExperimentalAuthState>,
    /// Persisted non-destructive per-conversation compaction boundaries (`compaction_checkpoints.json`).
    /// Keeps full scrollback intact in `conversations.db` while preventing per-turn re-compaction
    /// and preserving byte-identical prompt prefixes for provider KV caches.
    pub compaction_checkpoints:
        RwLock<HashMap<String, gestu_llm::compaction::CompactionCheckpoint>>,
    /// Per-conversation pinned system prompts so mid-conversation memory writes (`memory_learn`,
    /// `memory_store`), on-demand memory re-ranking, and prompt-word changes never mutate the
    /// static system prefix and wipe provider KV caches.
    session_system_prompts: RwLock<HashMap<String, PinnedSystemPrompt>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SystemPromptPinKey {
    service_id: String,
    model_id: String,
    is_local: bool,
    voice_mode: bool,
    dynamic_ui: bool,
    vector_art: bool,
    memory_enabled: bool,
    memory_writes_enabled: bool,
    scheduling_enabled: bool,
    soul_hash: u64,
    shared_folders_hash: u64,
    email_accounts_hash: u64,
    workspace_path: Option<PathBuf>,
    loaded_tools_section: Option<String>,
}

#[derive(Debug, Clone)]
struct PinnedSystemPrompt {
    key: SystemPromptPinKey,
    prompt: String,
}

/// Snapshot of workspace git dirty/untracked state captured before a user turn so `/rewind`
/// can restore edited files and remove newly created files back to their pre-turn state.
#[derive(Debug, Clone)]
pub struct TurnFileCheckpoint {
    pub label: String,
    pub repo_root: PathBuf,
    pub dirty_files: HashMap<PathBuf, Option<Vec<u8>>>,
    pub untracked_before: std::collections::HashSet<PathBuf>,
}

/// S9d: side-chat state. Borrows the active conversation as context
/// for each answer but writes NOTHING back — neither to the main
/// conversation nor to storage. Discarded on close.
#[derive(Default)]
pub struct SideChatState {
    pub open: std::sync::atomic::AtomicBool,
    pub busy: std::sync::atomic::AtomicBool,
    pub messages: RwLock<Vec<(bool, String)>>,
    pub streaming: RwLock<String>,
}

/// S9d: cap borrowed side-chat context to the newest messages within
/// a total char budget (keeps order; drops from the front).
pub fn cap_side_context(
    pairs: Vec<(ChatRole, String)>,
    max_chars: usize,
) -> Vec<(ChatRole, String)> {
    let mut total = 0usize;
    let mut kept: Vec<(ChatRole, String)> = Vec::new();
    for (role, text) in pairs.into_iter().rev() {
        let len = text.chars().count();
        if !kept.is_empty() && total + len > max_chars {
            break;
        }
        total += len;
        kept.push((role, text));
    }
    kept.reverse();
    kept
}

/// S17: cache ordering mirroring `list_conversations` SQL
/// (pinned DESC, updatedAt DESC, createdAt DESC, id ASC).
pub fn sort_conversations(cache: &mut Vec<Conversation>) {
    cache.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// S3b: plain-words label for a dispatch/task status (Projects UI).
/// Also exposed as `AppController::dispatch_status_label`.
pub fn dispatch_status_label(status: &WorkTaskStatus) -> &'static str {
    match status {
        WorkTaskStatus::Queued => "Waiting to start",
        WorkTaskStatus::Running => "Working",
        WorkTaskStatus::AwaitingReview => "Needs review",
        WorkTaskStatus::ChangesRequested => "Changes requested",
        WorkTaskStatus::Done => "Done",
        WorkTaskStatus::Failed => "Stopped with a problem",
        WorkTaskStatus::Cancelled => "Cancelled",
    }
}

/// S3b: project name derived from a folder path — its final component,
/// falling back to `"Project"` (e.g. a drive root like `C:\` has no
/// file name).
/// Strip the Win32 verbatim prefix (`\\?\`, incl. the `\\?\UNC\` form)
/// that `std::fs::canonicalize` stamps on paths. Stored/displayed
/// project roots read as plain `C:\...` / `\\server\share`; functionally
/// equivalent for every consumer here. Non-verbatim paths pass through.
pub fn strip_verbatim_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

pub fn project_name_for_folder(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Project".to_string())
}

/// S3b: validate a dispatch prompt. Returns the trimmed prompt, or the
/// layman error the UI should show. Pure (no controller needed) so the
/// error path is unit-testable without spawning anything.
pub fn validate_dispatch_prompt(prompt: &str) -> Result<&str, String> {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        Err("Tell Gestu what you'd like done.".to_string())
    } else {
        Ok(trimmed)
    }
}

/// S3b: build the `Queued` [`WorkTask`] `start_dispatch` persists.
/// Pure helper (test seam): title falls back to `"Dispatch"` when
/// blank, prompt is trimmed, `preset` becomes the persisted routing
/// preset id (`None` = inherit the settings default, resolved later
/// by `run_dispatch`).
pub fn build_dispatch_work_task(
    project_id: &str,
    title: &str,
    prompt: &str,
    preset: Option<SafetyPreset>,
) -> WorkTask {
    let now = Utc::now().timestamp_millis();
    let title = title.trim();
    WorkTask {
        id: Uuid::new_v4().to_string(),
        project_id: project_id.to_string(),
        worktree_id: None,
        title: if title.is_empty() {
            "Dispatch".to_string()
        } else {
            title.to_string()
        },
        prompt: prompt.trim().to_string(),
        status: WorkTaskStatus::Queued,
        conversation_id: None,
        safety_preset: preset.map(|p| p.id().to_string()),
        model_instance_id: None,
        model_id: None,
        thinking_depth: None,
        base_sha: None,
        pr_url: None,
        pr_number: None,
        pushed_at: None,
        created_at: now,
        updated_at: now,
    }
}

/// S7a: validation + build for a scheduled/webhook dispatch task
/// (test seam, house `*_in` pattern — `AppController` construction
/// touches DPAPI/tray, so tests drive this against a temp store).
///
/// The project must exist and not be archived; both failures collapse
/// to `"That project is no longer available."` (a scheduled/webhook
/// caller cannot pick another project interactively). The preset is
/// `preset_id` parsed via [`SafetyPreset::from_name`] (unknown → its
/// Standard fallback), defaulting to Standard when `None` — never the
/// interactive settings preset: there is no user present to have
/// chosen it for an unattended run, so inheriting it silently would
/// widen (or narrow) the run's authority without a recorded choice.
/// Blank titles fall back to `"Scheduled job"`.
pub fn build_scheduled_work_task_in(
    store: &ConversationStore,
    project_id: &str,
    title: &str,
    prompt: &str,
    preset_id: Option<&str>,
) -> Result<WorkTask, String> {
    let project = store
        .get_project(project_id)
        .map_err(|e| format!("Couldn't load your projects. Please try again. ({e})"))?;
    match project {
        Some(p) if !p.archived => {}
        _ => return Err("That project is no longer available.".to_string()),
    }
    let prompt = validate_dispatch_prompt(prompt)?;
    // Never inherit the interactive settings preset silently (see above).
    // S50: absent preset defaults to Safe (Read-Only first-run posture).
    let preset = preset_id
        .map(SafetyPreset::from_name)
        .unwrap_or(SafetyPreset::Safe);
    let mut task = build_dispatch_work_task(project_id, title, prompt, Some(preset));
    if title.trim().is_empty() {
        task.title = "Scheduled job".to_string();
    }
    Ok(task)
}

/// S3b: store-backed core of [`AppController::create_project_from_folder`]
/// (test seam: `AppController::initialize` touches DPAPI/tray/single-
/// instance, so tests drive this against a temp [`ConversationStore`]).
///
/// Rejects anything that is not an existing directory with
/// `"Please pick a folder."`. `remote_url` is deliberately `None`:
/// `gestu_tools::git` has no remote helper yet (follow-up; `git.rs` is
/// owned elsewhere). Does NOT add the folder to shared folders —
/// dispatch roots are worktree-scoped already (S0).
pub fn create_project_from_folder_in(
    store: &ConversationStore,
    path: &Path,
) -> Result<Project, String> {
    if !path.is_dir() {
        return Err("Please pick a folder.".to_string());
    }
    let canonical = std::fs::canonicalize(path).map_err(|_| "Please pick a folder.".to_string())?;
    let now = Utc::now().timestamp_millis();
    let project = Project {
        id: Uuid::new_v4().to_string(),
        name: project_name_for_folder(&canonical),
        // Canonicalize yields the `\\?\` verbatim prefix; store the
        // plain form (display strip in projects.rs covers older rows).
        root_path: strip_verbatim_prefix(&canonical.to_string_lossy()),
        remote_url: None,
        default_branch: git::current_branch(&canonical).ok().flatten(),
        created_at: now,
        updated_at: now,
        archived: false,
    };
    store
        .create_project(&project)
        .map_err(|e| format!("Couldn't save this project. Please try again. ({e})"))
}

/// S3b: count tasks in `AwaitingReview` across every project
/// (test seam for `AppController::awaiting_review_count`).
/// Storage has no cross-project status query, so this lists all
/// projects (archived included, so nothing waiting on the user is
/// silently hidden) and sums the per-project status-filtered lists —
/// fine at this scale; a dedicated storage query is a follow-up.
/// Store errors degrade to the count gathered so far (never panics).
pub fn awaiting_review_count_in(store: &ConversationStore) -> usize {
    let projects = store.list_projects(true).unwrap_or_default();
    let mut total = 0usize;
    for project in &projects {
        if let Ok(tasks) = store.list_work_tasks(&project.id, Some(WorkTaskStatus::AwaitingReview))
        {
            total += tasks.len();
        }
    }
    total
}

// ---------------------------------------------------------------------------
// S5: review glue (diff / annotations / keep / ask-for-changes / undo)
// Surgical additions next to the PM glue above; the `*_in` free fns are
// the test seams (no controller/spawn needed), mirroring
// `create_project_from_folder_in`.
// ---------------------------------------------------------------------------

pub const REVIEW_JOB_NOT_FOUND: &str = "This job couldn't be found.";
pub const REVIEW_SAFE_COPY_GONE: &str = "The safe copy for this job is gone.";
pub const REVIEW_SAFE_COPY_WRONG: &str =
    "That job's safe copy looks wrong \u{2014} nothing was changed.";

/// S5 containment: the resolved worktree must be a proper descendant of
/// the canonical project root (dispatch worktrees live under
/// `<root>/.gestu-worktrees/<task>`). Both sides are canonicalized so
/// junction/symlink ancestors and `\\?\` verbatim prefixes resolve
/// consistently. Pure path logic + fs metadata only — unit-testable.
pub fn contained_worktree_path(project_root: &Path, worktree: &Path) -> Result<PathBuf, String> {
    let root =
        std::fs::canonicalize(project_root).map_err(|_| REVIEW_SAFE_COPY_WRONG.to_string())?;
    let wt = std::fs::canonicalize(worktree).map_err(|_| REVIEW_SAFE_COPY_WRONG.to_string())?;
    if wt == root || !wt.starts_with(&root) {
        return Err(REVIEW_SAFE_COPY_WRONG.to_string());
    }
    Ok(wt)
}

/// S16-editor containment for a Harness Files-preview save: canonicalize
/// the workspace root and the target's PARENT (junction-safe, like
/// `contained_worktree_path`), then re-join the file name. The target
/// file itself need not exist yet, but its parent must resolve inside
/// the workspace root.
pub fn contained_save_path(root: &Path, path: &Path) -> Result<PathBuf, String> {
    const OUTSIDE: &str = "That file is outside the workspace \u{2014} nothing was changed.";
    let canon_root = std::fs::canonicalize(root).map_err(|_| OUTSIDE.to_string())?;
    let parent = path.parent().ok_or_else(|| OUTSIDE.to_string())?;
    let file_name = path.file_name().ok_or_else(|| OUTSIDE.to_string())?;
    let canon_parent = std::fs::canonicalize(parent).map_err(|_| OUTSIDE.to_string())?;
    if !canon_parent.starts_with(&canon_root) {
        return Err(OUTSIDE.to_string());
    }
    let joined = canon_parent.join(file_name);
    // S25 audit fix: the leaf itself must not be a symlink/junction —
    // fs::write follows it, and a link planted in the workspace would
    // otherwise redirect the save outside the root. Existing regular
    // files must also canonicalize inside the root.
    if let Ok(md) = std::fs::symlink_metadata(&joined) {
        if md.file_type().is_symlink() {
            return Err(
                "That file is a link to somewhere else \u{2014} nothing was changed.".to_string(),
            );
        }
        if md.is_file() {
            if let Ok(canon) = std::fs::canonicalize(&joined) {
                if !canon.starts_with(&canon_root) {
                    return Err(OUTSIDE.to_string());
                }
            }
        }
    }
    Ok(joined)
}

/// Load (task, project, contained worktree path) for a review action.
/// Missing task/project -> `REVIEW_JOB_NOT_FOUND`; missing worktree
/// row/dir -> `REVIEW_SAFE_COPY_GONE`; escaping path -> WRONG.
fn resolve_review_worktree_in(
    store: &ConversationStore,
    task_id: &str,
) -> Result<(WorkTask, Project, PathBuf), String> {
    let task = store
        .get_work_task(task_id)
        .map_err(|_| REVIEW_JOB_NOT_FOUND.to_string())?
        .ok_or_else(|| REVIEW_JOB_NOT_FOUND.to_string())?;
    let project = store
        .get_project(&task.project_id)
        .map_err(|_| REVIEW_JOB_NOT_FOUND.to_string())?
        .ok_or_else(|| REVIEW_JOB_NOT_FOUND.to_string())?;
    let wt_id = task
        .worktree_id
        .clone()
        .ok_or_else(|| REVIEW_SAFE_COPY_GONE.to_string())?;
    let row = store
        .list_worktrees(&project.id)
        .map_err(|_| REVIEW_SAFE_COPY_GONE.to_string())?
        .into_iter()
        .find(|w| w.id == wt_id)
        .ok_or_else(|| REVIEW_SAFE_COPY_GONE.to_string())?;
    let raw_path = PathBuf::from(&row.path);
    if !raw_path.is_dir() {
        return Err(REVIEW_SAFE_COPY_GONE.to_string());
    }
    let contained = contained_worktree_path(Path::new(&project.root_path), &raw_path)?;
    Ok((task, project, contained))
}

/// S5: agent-facing digest of unresolved annotations, exact format:
/// `"Please make these changes:\n\n- <path>:<line> \u{2014} <body>"`
/// per note (path/line segments omitted when the anchor lacks them).
pub fn annotation_digest(annotations: &[ReviewAnnotation]) -> String {
    let mut lines: Vec<String> = Vec::with_capacity(annotations.len());
    for ann in annotations {
        let body = ann.body.trim();
        let line = match (&ann.path, ann.line) {
            (Some(p), Some(l)) => format!("- {p}:{l} \u{2014} {body}"),
            (Some(p), None) => format!("- {p} \u{2014} {body}"),
            _ => format!("- {body}"),
        };
        lines.push(line);
    }
    format!("Please make these changes:\n\n{}", lines.join("\n"))
}

/// Store-backed core of `add_review_annotation` (test seam).
pub fn add_review_annotation_in(
    store: &ConversationStore,
    task_id: &str,
    path: Option<&str>,
    line: Option<i64>,
    side: Option<&str>,
    body: &str,
) -> Result<ReviewAnnotation, String> {
    if body.trim().is_empty() {
        return Err("Write a note first.".to_string());
    }
    let task = store
        .get_work_task(task_id)
        .map_err(|_| REVIEW_JOB_NOT_FOUND.to_string())?
        .ok_or_else(|| REVIEW_JOB_NOT_FOUND.to_string())?;
    let clean_opt = |v: Option<&str>| {
        v.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let ann = ReviewAnnotation {
        id: Uuid::new_v4().to_string(),
        work_task_id: task.id.clone(),
        path: clean_opt(path),
        line,
        side: clean_opt(side),
        body: body.trim().to_string(),
        resolved: false,
        created_at: Utc::now().timestamp_millis(),
    };
    store
        .insert_annotation(&ann)
        .map_err(|e| format!("Couldn't save this note. Please try again. ({e})"))
}

/// Store-backed core of `list_review_annotations`: unresolved first,
/// then created-at (then id) — the order the review UI renders.
pub fn list_review_annotations_in(
    store: &ConversationStore,
    task_id: &str,
) -> Result<Vec<ReviewAnnotation>, String> {
    let mut all = store
        .list_annotations(task_id, true)
        .map_err(|e| format!("Couldn't load your notes. Please try again. ({e})"))?;
    all.sort_by(|a, b| {
        a.resolved
            .cmp(&b.resolved)
            .then(a.created_at.cmp(&b.created_at))
            .then(a.id.cmp(&b.id))
    });
    Ok(all)
}

/// What `request_changes_in` persisted (spawn/resolve/status are the
/// controller's job, after a successful spawn).
#[derive(Debug)]
pub struct RequestChangesOutcome {
    pub followup: WorkTask,
    pub annotation_ids: Vec<String>,
}

/// Store-backed core of `request_changes` (test seam): validates >=1
/// unresolved annotation, persists the follow-up task in the SAME
/// worktree + SAME conversation as the reviewed task. Does not spawn,
/// resolve annotations, or flip the previous task's status.
pub fn request_changes_in(
    store: &ConversationStore,
    task_id: &str,
) -> Result<RequestChangesOutcome, String> {
    let prev = store
        .get_work_task(task_id)
        .map_err(|_| REVIEW_JOB_NOT_FOUND.to_string())?
        .ok_or_else(|| REVIEW_JOB_NOT_FOUND.to_string())?;
    let open = store
        .list_annotations(task_id, false)
        .map_err(|e| format!("Couldn't load your notes. Please try again. ({e})"))?;
    if open.is_empty() {
        return Err("Add at least one note first.".to_string());
    }
    let prompt = annotation_digest(&open);
    let now = Utc::now().timestamp_millis();
    let followup = WorkTask {
        id: Uuid::new_v4().to_string(),
        project_id: prev.project_id.clone(),
        worktree_id: prev.worktree_id.clone(),
        title: "Changes requested".to_string(),
        prompt,
        status: WorkTaskStatus::Queued,
        conversation_id: prev.conversation_id.clone(),
        safety_preset: prev.safety_preset.clone(),
        model_instance_id: prev.model_instance_id.clone(),
        model_id: prev.model_id.clone(),
        thinking_depth: prev.thinking_depth.clone(),
        base_sha: prev.base_sha.clone(),
        pr_url: None,
        pr_number: None,
        pushed_at: None,
        created_at: now,
        updated_at: now,
    };
    store
        .create_work_task(&followup)
        .map_err(|e| format!("Couldn't save this dispatch. Please try again. ({e})"))?;
    let annotation_ids = open.iter().map(|a| a.id.clone()).collect();
    Ok(RequestChangesOutcome {
        followup,
        annotation_ids,
    })
}

/// Recursively collect files under an untracked directory entry
/// (porcelain reports wholly-untracked dirs once), bounded in depth
/// and count. Paths are worktree-relative.
fn expand_untracked_dir(worktree: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > 8 || out.len() >= 512 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            expand_untracked_dir(worktree, &path, depth + 1, out);
        } else if let Ok(rel) = path.strip_prefix(worktree) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
            if out.len() >= 512 {
                return;
            }
        }
    }
}

/// Read an untracked file with canonical containment vs the worktree
/// (junction ancestors resolved by `canonicalize` on both sides),
/// capped at the review byte limit. Any escape/failure -> `None`.
fn read_contained_bounded(worktree: &Path, full: &Path) -> Option<Vec<u8>> {
    use std::io::Read as _;

    let root = std::fs::canonicalize(worktree).ok()?;
    let canon = std::fs::canonicalize(full).ok()?;
    if canon == root || !canon.starts_with(&root) {
        return None;
    }
    let file = std::fs::File::open(&canon).ok()?;
    let mut bytes = Vec::new();
    file.take((crate::ui::projects::MAX_UNTRACKED_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes)
}

impl AppController {
    pub fn initialize(
        enable_debug_server: bool,
        start_minimized: bool,
        diagnostics: Arc<DiagnosticsLogBuffer>,
    ) -> Result<Option<Arc<Self>>, String> {
        let data_dir = WindowsHost::data_dir();
        let (instance_outcome, mut instance_rx) = acquire_or_activate(&data_dir);
        let guard = match instance_outcome {
            SingleInstanceOutcome::ActivatedExisting => return Ok(None),
            SingleInstanceOutcome::Primary(g) => g,
        };

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("Tokio runtime error: {e}"))?;

        let secure_dir = WindowsHost::secure_dir(&data_dir);
        if let Err(error) = std::fs::create_dir_all(&secure_dir) {
            return Err(format!(
                "Gestu could not create a profile in {}. Choose a writable folder. No existing data has been reset. ({error})",
                data_dir.display()
            ));
        }
        let dpapi = DpapiSettings::open_preserving_secrets(&secure_dir)
            .map_err(|e| format!("Failed opening encrypted store: {e}"))?;
        let store: Arc<dyn SettingsStore> = Arc::new(dpapi);
        let db_key = get_or_create_db_key(store.as_ref())
            .map_err(|e| format!("Failed resolving database key: {e}"))?;
        let db_path = WindowsHost::db_path(&data_dir);
        let conversations_db = Arc::new(
            ConversationStore::open(&db_path, &db_key)
                .map_err(|e| format!("Failed opening encrypted SQLCipher DB: {e}"))?,
        );

        let settings = AppSettings::new(store);
        let memory_store = Arc::new(MemoryStore::with_db(
            settings.clone(),
            conversations_db.clone(),
        ));
        let task_store = Arc::new(TaskStore::new(settings.clone()));
        let commitment_store = Arc::new(CommitmentStore::new(settings.clone()));
        let run_ledger = Arc::new(RunLedgerStore::new(settings.clone()));
        let trust_ledger = Arc::new(TrustLedgerStore::new(settings.clone()));
        let heartbeat_store = Arc::new(HeartbeatStore::new(settings.clone()));

        let (ui_tx, ui_rx) = mpsc::unbounded_channel();
        let ui_tx_gate = ui_tx.clone();
        let gates = Arc::new(ConsentGates::new(
            settings.clone(),
            Some(Arc::new(move |msg: &str| {
                // S9e: only toast (and raise the window) when Gestu
                // isn't already in front; the Approve Center banner
                // covers the focused case.
                if show_windows_toast_if_unfocused("Gestu Approval Required", msg) {
                    let _ = ui_tx_gate.send(UiNotification::WindowActivate);
                }
                let _ = ui_tx_gate.send(UiNotification::Refresh);
            })),
        ));

        let job_object = WindowsJobObject::create().ok().map(Arc::new);
        let attach_job: Option<gestu_tools::registry::AttachToJobFn> =
            job_object.clone().map(|job| {
                let f: gestu_tools::registry::AttachToJobFn = Arc::new(move |pid| {
                    let _ = job.assign_pid(pid);
                });
                f
            });

        let http_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            // Keep reqwest's socket read_timeout >= 300s so it never shadows per-request TTFB
            // timeouts (180s remote / 300s local); per-chunk 150s stall detection runs inside
            // gestu-llm's SSE stream loops.
            .read_timeout(Duration::from_secs(300))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let pinned_notes = Arc::new(std::sync::Mutex::new(String::new()));
        let workspace_dir = resolved_gestu_workspace();
        let base_tool_ctx = ToolContext {
            settings: settings.clone(),
            data_dir: data_dir.clone(),
            workspace_dir: workspace_dir.clone(),
            conversation_id: settings.current_conversation_id(),
            unattended: false,
            pinned_notes: pinned_notes.clone(),
            http_client: http_client.clone(),
            memory_store: memory_store.clone(),
            task_store: task_store.clone(),
            commitment_store: commitment_store.clone(),
            trust_ledger: trust_ledger.clone(),
            gates: Some(gates.clone()),
            attach_child_pid: attach_job.clone(),
            subagent_mode: None,
            browser_profile: None,
        };
        // Global registry = build for the global workspace, via the same root-override
        // helper per-dispatch registries use. Built with `ToolRegistry::new` (not
        // `with_context`) so the global fs tools keep resolving against
        // `settings.shared_folders()` exactly as before; `with_context` is only for
        // per-dispatch clones that must re-root their fs tools (see AppController).
        let tool_ctx = Arc::new(tool_context_for_root(
            &base_tool_ctx,
            workspace_dir.clone(),
            settings.current_conversation_id(),
        ));
        let registry = Arc::new(ToolRegistry::new(tool_ctx, all_builtin_tools()));
        gestu_tools::browser::install_browser_driver(Arc::new(
            crate::browser_pane::DesktopBrowserDriver::new(settings.clone(), data_dir.clone()),
        ));
        let mcp_manager = Arc::new(
            McpServerManager::new(settings.clone())
                .with_optional_attach_child_pid(attach_job.clone()),
        );
        gestu_tools::mcp::manager::set_global_mcp_manager(mcp_manager.clone());
        {
            let hook_ws = workspace_dir.clone();
            let hook_data = data_dir.clone();
            let hook_settings = settings.clone();
            let perm_hook: gestu_tools::gates::PermissionHookFn =
                Arc::new(move |_event, title, target| {
                    let ws = hook_ws.clone();
                    let data = hook_data.clone();
                    let privacy = hook_settings.total_privacy_mode();
                    let title = title.to_string();
                    let target = target.to_string();
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            let _ = gestu_tools::hooks::run_hooks_layered(
                                &ws,
                                Some(&data),
                                true,
                                privacy,
                                gestu_tools::hooks::HookEvent::PermissionRequest,
                                &title,
                                &serde_json::json!({ "title": title, "target": target }),
                            )
                            .await;
                        });
                    }
                });
            gates.action.set_permission_hook(Arc::clone(&perm_hook));
            gates.root.set_permission_hook(perm_hook);
        }
        let provisioner = ProKeyProvisioner::new(http_client.clone());
        let free_cloud = Arc::new(FreeManagedCloudManager::new(
            settings.clone(),
            provisioner.clone(),
        ));
        let pro_manager = Arc::new(ProManager::new(settings.clone(), provisioner));
        let stored_local_cfg = settings.local_engine_launch_config();
        let local_cfg = local_llama_config_from_settings(&stored_local_cfg, &data_dir);
        let extra_runner_dirs: Vec<PathBuf> = stored_local_cfg
            .model_folders
            .iter()
            .map(PathBuf::from)
            .collect();
        let mut local_llama_engine = LocalLlamaEngine::new(http_client.clone(), local_cfg)
            .with_extra_search_dirs(extra_runner_dirs);
        let memory_ui = ui_tx.clone();
        local_llama_engine.set_memory_callback(Arc::new(move |reason| {
            if let Some(message) = reason {
                let _ = memory_ui.send(UiNotification::StatusMessage(message));
            }
            let _ = memory_ui.send(UiNotification::Refresh);
        }));
        if let Some(job_cb) = attach_job.clone() {
            local_llama_engine = local_llama_engine.with_child_pid_callback(job_cb);
        }
        local_llama_engine.set_basalt_exe_path(settings.basalt_exe_path());
        local_llama_engine.set_safetensors_runtime_cmd(settings.safetensors_runtime_cmd());
        let local_llama = Arc::new(local_llama_engine);
        let engine = Arc::new(
            ChatTurnEngine::new(http_client, Some(pro_manager.clone()))
                .with_free_cloud(free_cloud.clone())
                .with_local_llama(local_llama.clone())
                .with_settings(settings.clone())
                .with_trace_dir(data_dir.join("logs")),
        );
        let tts = Arc::new(WindowsTts::new().with_optional_attach_child_pid(attach_job.clone()));
        let stt = Arc::new(WindowsStt::new().with_optional_attach_child_pid(attach_job.clone()));
        let skills = Arc::new(SkillManager::new(
            settings.clone(),
            data_dir.clone(),
            Some(workspace_dir.clone()),
        ));
        let email_store = Arc::new(EmailAccountStore::new(settings.clone()));
        let harness_root = settings
            .shared_folders()
            .into_iter()
            .map(|f| PathBuf::from(f.path))
            .find(|p| p.is_dir())
            .unwrap_or_else(|| workspace_dir.clone());
        let harness = HarnessWorkspaceState::new_deferred(harness_root, runtime.handle().clone());
        harness.set_attach_child_pid(attach_job);
        harness.set_skills_context_deferred(settings.clone(), data_dir.clone());
        // S50 + Full Access unification: sandbox mode persists across launches and stays
        // 1:1 synchronized with the global Full Access / Turbo setting so switching Harness
        // to Full Access enables Full Access globally (and vice versa).
        {
            let persist_settings = settings.clone();
            let ui_tx_sb = ui_tx.clone();
            let harness_cb = harness.clone();
            let saved_mode = crate::ui::harness::HarnessSandboxMode::from_id(Some(
                &settings.harness_sandbox_mode_id(),
            ));
            let pro_locked = gestu_llm::pro::is_feature_locked_now(
                gestu_llm::pro::ProFeature::FullAccessMode,
                &settings,
            );
            let initial_mode = if !pro_locked
                && (settings.is_full_access_mode()
                    || saved_mode == crate::ui::harness::HarnessSandboxMode::FullAccess)
            {
                settings.set_full_access_mode(true);
                settings.set_safety_preset(SafetyPreset::FullAccess);
                settings.set_harness_sandbox_mode(crate::ui::harness::HarnessSandboxMode::FullAccess);
                crate::ui::harness::HarnessSandboxMode::FullAccess
            } else if saved_mode == crate::ui::harness::HarnessSandboxMode::FullAccess {
                settings.set_harness_sandbox_mode(
                    crate::ui::harness::HarnessSandboxMode::WorkspaceWrite,
                );
                crate::ui::harness::HarnessSandboxMode::WorkspaceWrite
            } else {
                saved_mode
            };
            harness.set_sandbox_mode_silent(initial_mode);
            harness.set_sandbox_mode_change_callback(Arc::new(move |mode| {
                if mode == crate::ui::harness::HarnessSandboxMode::FullAccess {
                    if gestu_llm::pro::is_feature_locked_now(
                        gestu_llm::pro::ProFeature::FullAccessMode,
                        &persist_settings,
                    ) {
                        harness_cb.set_sandbox_mode_silent(
                            crate::ui::harness::HarnessSandboxMode::WorkspaceWrite,
                        );
                        let _ = ui_tx_sb.send(UiNotification::StatusMessage(
                            gestu_llm::pro::ProFeature::FullAccessMode.locked_message(),
                        ));
                        return;
                    }
                    persist_settings.set_harness_sandbox_mode_id(mode.id());
                    persist_settings.set_full_access_mode(true);
                    persist_settings.set_safety_preset(SafetyPreset::FullAccess);
                } else {
                    persist_settings.set_harness_sandbox_mode_id(mode.id());
                    if persist_settings.is_full_access_mode() {
                        persist_settings.set_full_access_mode(false);
                    }
                    if persist_settings.safety_preset() == SafetyPreset::FullAccess {
                        persist_settings.set_safety_preset(SafetyPreset::Standard);
                    }
                }
                let _ = ui_tx_sb.send(UiNotification::Refresh);
            }));
        }
        let ui_tx_harness = ui_tx.clone();
        harness.set_on_refresh(Arc::new(move || {
            let _ = ui_tx_harness.send(UiNotification::Refresh);
        }));

        let debug_server_enabled =
            enable_debug_server || std::env::var("GESTU_DEBUG_SERVER").as_deref() == Ok("1");

        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        // Load conversations and select or create current
        let saved = conversations_db.list_conversations().unwrap_or_default();
        let (current_id, current_msgs, all_convs) = if let Some(cid) =
            settings.current_conversation_id()
            && let Some(existing) = saved.iter().find(|c| c.id == cid)
        {
            let msgs = existing
                .messages
                .iter()
                .map(|m| m.to_chat_message())
                .collect();
            (existing.id.clone(), msgs, saved)
        } else if let Some(first) = saved.first() {
            settings.set_current_conversation_id(&first.id);
            let msgs = first.messages.iter().map(|m| m.to_chat_message()).collect();
            (first.id.clone(), msgs, saved)
        } else {
            let now = Utc::now().timestamp_millis();
            let fresh = Conversation {
                id: Uuid::new_v4().to_string(),
                messages: Vec::new(),
                created_at: now,
                updated_at: now,
                title: "New Chat".into(),
                r#type: Conversation::TYPE_CHAT.into(),
                shell_transcript: Vec::new(),
                pinned: false,
                folder_id: None,
                archived: false,
                pinned_notes: String::new(),
                project_id: None,
                worktree_id: None,
                work_task_id: None,
            };
            let _ = conversations_db.upsert_conversation(&fresh);
            settings.set_current_conversation_id(&fresh.id);
            let id = fresh.id.clone();
            (id, Vec::new(), vec![fresh])
        };
        *lock_recover(&pinned_notes) = conversations_db
            .get_pinned_notes(&current_id)
            .unwrap_or_default();

        // Tray + Hotkey (disabled only if headless or fail-safe; non-fatal if missing)
        let icon_png = include_bytes!("../../../assets/icons/gestu-icon.png");
        let (tray, mut tray_rx) = SystemTrayController::start(icon_png);
        let (hotkey, mut hotkey_rx) = GlobalHotkey::register_ctrl_alt_space();

        // S1b: per-conversation turn-runtime registry + the shared
        // current-conversation cell the legacy-field proxies resolve
        // through. Register the initial conversation's runtime eagerly
        // so the active view always has one.
        let turn_runtimes: Arc<TurnRuntimeRegistry> = Arc::new(RwLock::new(HashMap::new()));
        let current_conversation_id = Arc::new(RwLock::new(current_id.clone()));
        let _ = crate::turn_runtime::runtime_for(&turn_runtimes, &current_id);
        let legacy_active = ActiveRuntimeRef::new(
            Arc::clone(&turn_runtimes),
            Arc::clone(&current_conversation_id),
        );

        let controller = Self {
            runtime,
            data_dir: data_dir.clone(),
            settings: settings.clone(),
            conversations_db,
            memory_store: memory_store.clone(),
            task_store: task_store.clone(),
            commitment_store: commitment_store.clone(),
            run_ledger: run_ledger.clone(),
            trust_ledger,
            heartbeat_store: heartbeat_store.clone(),
            gates: gates.clone(),
            registry: registry.clone(),
            mcp_manager: mcp_manager.clone(),
            pro_manager: pro_manager.clone(),
            free_cloud,
            local_llama: local_llama.clone(),
            local_slot: Default::default(),
            engine: engine.clone(),
            tts,
            stt,
            skills,
            diagnostics,
            email_store,
            harness,
            _job_object: job_object,
            _single_instance: guard,
            _tray: Some(tray),
            _hotkey: Some(hotkey),
            debug_server: None,
            debug_server_enabled,
            shutdown_tx,
            ui_tx: ui_tx.clone(),
            ui_rx: Mutex::new(Some(ui_rx)),
            active_route: RwLock::new(AppRoute::Chat),
            today_drawer_open: AtomicBool::new(false),
            home: Default::default(),
            sidebar_collapsed: AtomicBool::new(false),
            active_settings_section: RwLock::new(SettingsSection::General),
            current_conversation_id,
            selected_folder_id: RwLock::new(None),
            saved_conversations: RwLock::new(Arc::new(all_convs)),
            chat_messages: RwLock::new(Arc::new(current_msgs)),
            pending_attachments: RwLock::new(Vec::new()),
            turn_runtimes: Arc::clone(&turn_runtimes),
            is_streaming: ActiveStreamingFlag::new(legacy_active.clone()),
            stream_text: ActiveStringSlot::text(legacy_active.clone()),
            stream_reasoning: ActiveStringSlot::reasoning(legacy_active.clone()),
            stream_status: ActiveStringSlot::status(legacy_active),
            last_telemetry: RwLock::new(None),
            quota_lockout: RwLock::new(None),
            is_dictating: AtomicBool::new(false),
            voice_mode: AtomicBool::new(false),
            capture: crate::voice::VoiceCapture::default(),
            speech_pack: Default::default(),
            dictation_generation: AtomicUsize::new(0),
            voice_silent_restarts: AtomicUsize::new(0),
            voice_live_status: RwLock::new(String::new()),
            voice_card_collapsed: AtomicBool::new(false),
            dictation_partial: RwLock::new(String::new()),
            is_speaking_msg_id: RwLock::new(None),
            speech_epoch: watch::channel(0u64).0,
            last_ui_issues: RwLock::new(ConversationFeedbackMap::default()),
            last_db_issue: RwLock::new(None),
            last_widget_report: RwLock::new(ConversationFeedbackMap::default()),
            tts_voices_cache: Arc::new(RwLock::new(Vec::new())),
            mcp_statuses: Arc::new(RwLock::new(HashMap::new())),
            geometry_debouncer: Mutex::new(GeometryDebouncer::default()),
            geometry_timer: Mutex::new(None),
            message_versions: RwLock::new(MessageVersionStore::default()),
            pending_undo_delete: Mutex::new(None),
            undo_token_seq: AtomicU64::new(1),
            dynamic_ui_store: Arc::new(Mutex::new(DynamicUiStore::default())),
            image_cache: Mutex::new(HashMap::new()),
            pinned_notes,
            composer_menu: RwLock::new(None),
            start_minimized,
            browser_url_by_project: RwLock::new(HashMap::new()),
            browser_design_mode: AtomicBool::new(false),
            browser_profile_ui: Arc::new(std::sync::Mutex::new(BrowserProfileUiState::default())),
            update_available: Arc::new(RwLock::new(None)),
            mobile_pairing: Arc::new(crate::mobile_server::MobilePairing::default()),
            relay_poller_running: std::sync::atomic::AtomicBool::new(false),
            relay_control: Arc::default(),
            side_chat: Arc::new(SideChatState::default()),
            turn_checkpoints: Mutex::new(Vec::new()),
            exp_auth: Arc::new(crate::subscription_auth_flow::ExperimentalAuthState::default()),
            compaction_checkpoints: RwLock::new(load_compaction_checkpoints(&data_dir)),
            session_system_prompts: RwLock::new(HashMap::new()),
        };

        let arc_tmp = Arc::new(controller);
        // Note: Start debug server cleanly using Arc<Self> if enabled
        let arc_ctrl = if debug_server_enabled {
            let mut mutable = Arc::try_unwrap(arc_tmp)
                .ok()
                .expect("unique right after init");
            let weak_slot: Arc<RwLock<Option<std::sync::Weak<Self>>>> = Arc::new(RwLock::new(None));
            let bridge = Arc::new(ControllerDebugBridge {
                target: weak_slot.clone(),
            });
            mutable.debug_server = DesktopDebugServer::start(&data_dir, bridge).ok();
            let arc = Arc::new(mutable);
            *write_recover(&weak_slot) = Some(Arc::downgrade(&arc));
            arc
        } else {
            arc_tmp
        };

        // Wire Harness Agent prompt dispatch & Take Over / interrupt to ChatTurnEngine + TurnRuntime
        let weak_harness_ctrl = Arc::downgrade(&arc_ctrl);
        arc_ctrl
            .harness
            .set_on_agent_prompt(Arc::new(move |prompt| {
                if let Some(ctrl) = weak_harness_ctrl.upgrade() {
                    ctrl.run_harness_agent_prompt(prompt);
                }
            }));
        let weak_harness_int = Arc::downgrade(&arc_ctrl);
        arc_ctrl.harness.set_on_interrupt(Arc::new(move || {
            if let Some(ctrl) = weak_harness_int.upgrade() {
                ctrl.stop_harness_turn();
            }
        }));
        arc_ctrl
            .harness
            .set_todo_conversation_id(arc_ctrl.settings.current_conversation_id());

        // Wire depth-bounded `subagent` tool to real isolated ChatTurnEngine child turns,
        // recover any crash-orphaned subagent records from previous runs off the UI thread,
        // and refresh the UI automatically whenever a subagent transitions state.
        {
            let recover_dir = arc_ctrl.data_dir.clone();
            let ui_tx_rec = arc_ctrl.ui_tx.clone();
            arc_ctrl.runtime.spawn_blocking(move || {
                let recovered = gestu_tools::subagent::SubagentManager::global()
                    .recover_orphaned_on_startup(&recover_dir);
                if recovered > 0 {
                    let _ = ui_tx_rec.send(UiNotification::Refresh);
                }
            });
        }
        arc_ctrl.harness.reload_workspace_metadata_async();
        let ui_tx_sub = arc_ctrl.ui_tx.clone();
        gestu_tools::subagent::SubagentManager::global().set_on_change_callback(Arc::new(
            move || {
                let _ = ui_tx_sub.send(UiNotification::Refresh);
            },
        ));
        gestu_tools::subagent::install_subagent_runner(Arc::new(AppSubagentRunner {
            ctrl: Arc::downgrade(&arc_ctrl),
        }));

        // Install the selection gate before any scheduled task or warm-up can start.
        arc_ctrl.local_llama.permit_only("");
        arc_ctrl.restore_local_slot(
            !arc_ctrl.start_minimized && std::env::var("GESTU_NO_WARMUP").as_deref() != Ok("1"),
        );
        // Spawn scheduler + MCP initial sync + TTS voice discovery + gate/tray/hotkey forwarders inside Tokio runtime
        let weak_sched_ctrl = Arc::downgrade(&arc_ctrl);
        let sched_dispatch: ScheduledDispatchFn =
            Arc::new(move |project_id, prompt, preset_id, title| {
                let weak = weak_sched_ctrl.clone();
                Box::pin(async move {
                    let ctrl = weak
                        .upgrade()
                        .ok_or_else(|| "Gestu is shutting down.".to_string())?;
                    ctrl.run_scheduled_dispatch(&project_id, &title, &prompt, preset_id.as_deref())
                })
            });
        let mut background = tool_context_for_root(
            &arc_ctrl.registry.context,
            arc_ctrl.registry.context.workspace_dir.clone(),
            None,
        );
        background.unattended = true;
        let sched_deps = Arc::new(SchedulerDeps {
            settings: arc_ctrl.settings.clone(),
            task_store: arc_ctrl.task_store.clone(),
            commitment_store: arc_ctrl.commitment_store.clone(),
            run_ledger: arc_ctrl.run_ledger.clone(),
            heartbeat_store: arc_ctrl.heartbeat_store.clone(),
            memory_store: arc_ctrl.memory_store.clone(),
            engine: arc_ctrl.engine.clone(),
            registry: Arc::new(
                arc_ctrl
                    .registry
                    .with_context_keeping_shared_folders(background),
            ),
            pro: arc_ctrl.pro_manager.clone(),
            dispatch_callback: Some(sched_dispatch),
            webhook_port_file: Some(data_dir.join(WEBHOOK_PORT_FILENAME)),
        });
        let sched_db = arc_ctrl.conversations_db.clone();
        arc_ctrl.runtime.spawn(async move {
            spawn_scheduler_with_db(sched_deps, Some(sched_db), shutdown_rx);
        });
        // Orphaned dispatch recovery (Running → Failed, Queued → resume).
        arc_ctrl.recover_orphaned_tasks();
        // S16: resume relay inbox polling when already paired.
        crate::relay_client::start_relay_poller_if_paired(&arc_ctrl);

        // Silent startup update check (opt-in, privacy-gated, <=1/day;
        // errors log only and never block startup).
        if update_check_due(
            arc_ctrl.settings.update_check_enabled(),
            arc_ctrl.settings.total_privacy_mode(),
            arc_ctrl.settings.last_update_check_epoch_ms(),
            Utc::now().timestamp_millis(),
        ) {
            arc_ctrl.spawn_update_check();
        }

        // Reconcile Free managed route against current paid entitlement & privacy state on startup.
        let startup_now = Utc::now().timestamp_millis();
        arc_ctrl.free_cloud.reconcile_route(
            arc_ctrl.pro_manager.effective_plan(startup_now).is_paid(),
            startup_now,
        );

        // Background startup licence refresh (privacy-gated) so revocations, cancellations,
        // and auto-renewals reconcile without waiting for a manual click in Settings.
        if !arc_ctrl.settings.total_privacy_mode()
            && arc_ctrl.pro_manager.has_stored_licence_token()
        {
            let pro_ctrl = arc_ctrl.clone();
            arc_ctrl.runtime.spawn(async move {
                let now = Utc::now().timestamp_millis();
                let ent = pro_ctrl.pro_manager.entitlement_at(now);
                let need_key = !ent.allowed
                    || (ent.plan != gestu_llm::pro::ProPlan::Unlock
                        && pro_ctrl.pro_manager.virtual_key_at(now).is_empty());
                let _ = pro_ctrl.pro_manager.refresh(need_key, now).await;
                let after = Utc::now().timestamp_millis();
                pro_ctrl
                    .free_cloud
                    .reconcile_route(pro_ctrl.pro_manager.effective_plan(after).is_paid(), after);
                let _ = pro_ctrl.ui_tx.send(UiNotification::Refresh);
            });
        }

        let pack = gestu_win::speech::pack::location(&arc_ctrl.data_dir);
        let pack_ready = gestu_win::speech::pack::ready(&pack);
        arc_ctrl
            .speech_pack
            .ready
            .store(pack_ready, Ordering::Release);
        crate::voice::overlay::start(Arc::downgrade(&arc_ctrl), arc_ctrl.shutdown_tx.subscribe());
        {
            let audio_ctrl = arc_ctrl.clone();
            arc_ctrl.runtime.spawn_blocking(move || {
                audio_ctrl.refresh_input_devices();
            });
        }
        // Auto-arm local hotword standby at launch when enabled so "Hey Gestu" / "Hey Agent" /
        // "Hey G" / "One more thing" work automatically whenever Gestu is running.
        if pack_ready
            && arc_ctrl.settings.wake_word_always_on()
            && std::env::var("GESTU_NO_AUTO_WAKE").as_deref() != Ok("1")
        {
            let wake_ctrl = arc_ctrl.clone();
            arc_ctrl.runtime.spawn(async move {
                tokio::time::sleep(Duration::from_millis(650)).await;
                if wake_ctrl.settings.wake_word_always_on()
                    && !wake_ctrl.voice_mode()
                    && !wake_ctrl.is_dictating.load(Ordering::SeqCst)
                {
                    wake_ctrl.start_background_wake_standby();
                }
            });
        }
        // Pre-warm Windows SAPI TTS voices cache in background so Settings renders without blocking
        let tts_warm = arc_ctrl.tts.clone();
        let tts_cache = arc_ctrl.tts_voices_cache.clone();
        let ui_tx_tts = arc_ctrl.ui_tx.clone();
        arc_ctrl.runtime.spawn(async move {
            if let Ok(voices) = tts_warm.list_voices().await
                && !voices.is_empty()
            {
                *write_recover(&tts_cache) = voices;
                let _ = ui_tx_tts.send(UiNotification::Refresh);
            }
        });

        // Initial MCP sync
        let mcp_ctrl = arc_ctrl.clone();
        arc_ctrl.runtime.spawn(async move {
            mcp_ctrl.mcp_manager.sync_all(&mcp_ctrl.registry).await;
            let st = mcp_ctrl.mcp_manager.status_snapshot().await;
            *write_recover(&mcp_ctrl.mcp_statuses) = st;
            let _ = mcp_ctrl.ui_tx.send(UiNotification::Refresh);
        });

        // Background forwarders: single-instance, tray, hotkey, consent gate updates
        let ui_tx_fwd = arc_ctrl.ui_tx.clone();
        arc_ctrl.runtime.spawn(async move {
            while instance_rx.recv().await.is_some() {
                let _ = ui_tx_fwd.send(UiNotification::WindowActivate);
            }
        });
        let ui_tx_tray = arc_ctrl.ui_tx.clone();
        arc_ctrl.runtime.spawn(async move {
            while let Some(act) = tray_rx.recv().await {
                match act {
                    TrayAction::Open => {
                        let _ = ui_tx_tray.send(UiNotification::WindowActivate);
                    }
                    TrayAction::NewChat => {
                        let _ = ui_tx_tray.send(UiNotification::WindowActivate);
                        let _ = ui_tx_tray.send(UiNotification::NewChat);
                    }
                    TrayAction::Settings => {
                        let _ = ui_tx_tray.send(UiNotification::WindowActivate);
                        let _ = ui_tx_tray.send(UiNotification::Navigate(AppRoute::Settings));
                    }
                    TrayAction::Quit => {
                        let _ = ui_tx_tray.send(UiNotification::Quit);
                    }
                }
            }
        });
        let ui_tx_hk = arc_ctrl.ui_tx.clone();
        arc_ctrl.runtime.spawn(async move {
            while hotkey_rx.recv().await.is_some() {
                let _ = ui_tx_hk.send(UiNotification::WindowActivate);
            }
        });

        // Watch all 5 gate channels to trigger instant banner refresh
        for mut rx in [
            arc_ctrl.gates.action.subscribe(),
            arc_ctrl.gates.root.subscribe(),
            arc_ctrl.gates.memory.subscribe(),
            arc_ctrl.gates.plan.subscribe(),
            arc_ctrl.gates.soul.subscribe(),
        ] {
            let tx_g = arc_ctrl.ui_tx.clone();
            let relay = arc_ctrl.relay_control.clone();
            arc_ctrl.runtime.spawn(async move {
                while rx.changed().await.is_ok() {
                    relay.request();
                    let _ = tx_g.send(UiNotification::Refresh);
                }
            });
        }

        crate::model_picker::start_model_folder_suggestions(
            arc_ctrl.local_llama.clone(),
            arc_ctrl.ui_tx.clone(),
        );
        Ok(Some(arc_ctrl))
    }

    /// Latest available-update result from a silent/manual check, if any.
    pub fn update_available(&self) -> Option<UpdateCheckResult> {
        read_recover(&self.update_available).clone()
    }

    /// Mirror a check result into controller state (badge source). UI calls
    /// this after manual checks; the silent spawn below writes directly.
    pub fn refresh_update_available(&self, result: Option<UpdateCheckResult>) {
        *write_recover(&self.update_available) = result;
    }

    /// Spawn a silent update check on the runtime (shared by the startup
    /// due-check in `initialize` and the Settings auto-check toggle).
    /// Writes `last_update_check` immediately to avoid retry storms; on an
    /// available update stores controller state + Refreshes (badge), on
    /// error only logs. No-op when auto-check is off or privacy is on.
    pub fn spawn_update_check(self: &Arc<Self>) {
        if !self.settings.update_check_enabled() || self.settings.total_privacy_mode() {
            return;
        }
        self.settings
            .set_last_update_check_epoch_ms(Utc::now().timestamp_millis());
        let slot = self.update_available.clone();
        let ui_tx = self.ui_tx.clone();
        self.runtime.spawn(async move {
            match gestu_win::updater::check_for_update(env!("CARGO_PKG_VERSION")).await {
                Ok(info) if info.update_available => {
                    *write_recover(&slot) = Some(info);
                    let _ = ui_tx.send(UiNotification::Refresh);
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "silent update check failed");
                }
            }
        });
    }

    pub fn current_palette(&self, system_is_dark: bool) -> GestuPalette {
        palette_for(
            self.settings.theme_mode(),
            self.settings.canvas_background(),
            &self.settings.custom_canvas_color_hex(),
            &self.settings.custom_theme_primary_hex(),
            &self.settings.custom_theme_secondary_hex(),
            &self.settings.custom_theme_background_hex(),
            system_is_dark,
        )
    }

    pub fn load_geometry(&self) -> WindowGeometry {
        let geom = WindowsHost::load_window_geometry(&self.data_dir);
        lock_recover(&self.geometry_debouncer).seed_saved(geom);
        geom
    }

    pub(crate) fn current_geometry(&self) -> WindowGeometry {
        let g = lock_recover(&self.geometry_debouncer);
        g.pending.or(g.last_saved).unwrap_or_default()
    }

    pub fn save_geometry(&self, geom: WindowGeometry) {
        WindowsHost::save_window_geometry(&self.data_dir, geom);
    }

    pub fn schedule_geometry_save(self: &Arc<Self>, geom: WindowGeometry) {
        let rev = {
            let mut guard = lock_recover(&self.geometry_debouncer);
            guard.record(geom)
        };
        let Some(rev) = rev else {
            return;
        };
        let this = Arc::clone(self);
        let handle = self.runtime.spawn(async move {
            tokio::time::sleep(GEOMETRY_SAVE_DEBOUNCE).await;
            let to_save = {
                let mut guard = lock_recover(&this.geometry_debouncer);
                guard.take_if_revision(rev)
            };
            if let Some(g) = to_save {
                this.save_geometry(g);
            }
        });
        let mut timer_guard = lock_recover(&self.geometry_timer);
        if let Some(prev) = timer_guard.replace(handle) {
            prev.abort();
        }
    }

    pub fn flush_pending_geometry(&self) {
        if let Some(prev) = lock_recover(&self.geometry_timer).take() {
            prev.abort();
        }
        let to_save = {
            let mut guard = lock_recover(&self.geometry_debouncer);
            guard.flush()
        };
        if let Some(g) = to_save {
            self.save_geometry(g);
        }
    }

    pub(crate) fn can_select_provider(&self, i: &ServiceInstance) -> bool {
        let id = &i.instance_id;
        if !self.settings.service_instance_enabled(id) {
            return false;
        }
        if self.free_cloud.is_managed_instance(id) {
            return self.free_cloud.is_available();
        }
        if id == gestu_llm::pro::PAID_MANAGED_INSTANCE_ID {
            return !self.settings.total_privacy_mode()
                && self.pro_manager.managed_base_url_for_instance(i).is_some();
        }
        if gestu_llm::subscription_auth::subscription_instance_display_name(id).is_some() {
            return !self.settings.total_privacy_mode()
                && gestu_llm::subscription_auth::experimental_subscription_auth_enabled(
                    &self.settings,
                )
                && (id != gestu_llm::subscription_auth::OPENAI_SIWC_INSTANCE_ID
                    || gestu_llm::subscription_auth::load_openai_siwc_session(&self.settings)
                        .is_some_and(|s| !s.access_token.is_empty()));
        }
        if service_by_id(&i.service_id).is_on_device {
            // Preserve a paused local selection instead of silently routing it to the cloud.
            return id == &self.settings.current_service_id()
                || !self
                    .settings
                    .local_engine_launch_config()
                    .selected_local_model_id
                    .is_empty()
                || !self.settings.instance_effective_model_id(id).is_empty();
        }
        crate::provider::personal_ready(&self.settings, i)
    }

    fn ready_instances(&self) -> Vec<ServiceInstance> {
        let current = self.settings.current_service_id();
        crate::provider::ordered_instances(&self.settings, |i| {
            let id = &i.instance_id;
            // Managed and subscription routes always require explicit selection.
            let explicit = self.free_cloud.is_managed_instance(id)
                || id == gestu_llm::pro::PAID_MANAGED_INSTANCE_ID
                || gestu_llm::subscription_auth::subscription_instance_display_name(id).is_some();
            if explicit {
                return *id == current
                    && (!self.settings.total_privacy_mode())
                    && (self.free_cloud.is_managed_instance(id) || self.can_select_provider(i));
            }
            self.can_select_provider(i)
        })
    }

    pub fn active_service_instance(&self) -> Option<ServiceInstance> {
        self.ready_instances().into_iter().next()
    }

    pub fn repair_provider_selection(&self) {
        let next = self.active_service_instance();
        if let Some(next) = next {
            self.settings.set_current_service_id(&next.instance_id);
        }
        self.chat_model_changed();
    }

    /// The first run has no provider until a user chooses one. An old
    /// auto-selected Free row still requires explicit cloud opt-in.
    pub fn chat_setup_issue(&self) -> Option<String> {
        let Some(active) = self.active_service_instance() else {
            return Some("Choose a local model, a provider or Gestu Cloud before chatting.".into());
        };
        if self.free_cloud.is_managed_instance(&active.instance_id) {
            return self.free_cloud.check_access().err();
        }
        if service_by_id(&active.service_id).is_on_device && !self.local_chat_selected() {
            return Some(
                "Local chat is paused. Load a chat model in Local AI or select a cloud provider."
                    .into(),
            );
        }
        if service_by_id(&active.service_id).is_on_device
            && self.selected_local_model().is_empty()
            && self
                .settings
                .instance_effective_model_id(&active.instance_id)
                .is_empty()
        {
            return Some("Choose a model in Local AI to start chatting.".into());
        }
        None
    }

    pub fn select_free_cloud(&self) {
        if self.free_cloud.select_for_chat() {
            self.chat_model_changed();
            let _ = self.ui_tx.send(UiNotification::Refresh);
        } else {
            let reason = self
                .free_cloud
                .check_access()
                .err()
                .unwrap_or_else(|| "Gestu Cloud is unavailable.".into());
            let _ = self.ui_tx.send(UiNotification::StatusMessage(reason));
        }
    }

    pub fn active_provider_label(&self) -> (String, String) {
        if let Some(inst) = self.active_service_instance() {
            if self.free_cloud.is_managed_instance(&inst.instance_id) {
                return ("Gestu Cloud".into(), self.free_cloud.status_label());
            }
            if service_by_id(&inst.service_id).is_on_device {
                return (
                    "On this PC".into(),
                    crate::model_picker::local_model_display_name(&self.selected_local_model()),
                );
            }
            let pname = self.pro_manager.display_name_for_instance(&inst);
            let model = self
                .pro_manager
                .managed_prompt_alias(&inst)
                .unwrap_or_else(|| {
                    let m = self.settings.instance_effective_model_id(&inst.instance_id);
                    if m.is_empty() {
                        service_by_id(&inst.service_id)
                            .default_model
                            .unwrap_or("unselected")
                            .to_string()
                    } else {
                        m
                    }
                });
            (pname, model)
        } else {
            ("No model yet".into(), "Choose a model".into())
        }
    }

    pub fn new_conversation(&self) {
        let prev_id = read_recover(&self.current_conversation_id).clone();
        let now = Utc::now().timestamp_millis();
        let fresh = Conversation {
            id: Uuid::new_v4().to_string(),
            messages: Vec::new(),
            created_at: now,
            updated_at: now,
            title: "New Chat".into(),
            r#type: Conversation::TYPE_CHAT.into(),
            shell_transcript: Vec::new(),
            pinned: false,
            folder_id: None,
            archived: false,
            pinned_notes: String::new(),
            project_id: None,
            worktree_id: None,
            work_task_id: None,
        };
        let create_result = self.conversations_db.upsert_conversation(&fresh);
        sync_pinned_notes_on_switch(
            &self.conversations_db,
            &self.pinned_notes,
            Some(&prev_id),
            &fresh.id,
        );
        if let Err(e) = create_result {
            self.report_db_error("create conversation", &e);
        }
        self.settings.set_current_conversation_id(&fresh.id);
        self.end_voice_session();
        *write_recover(&self.current_conversation_id) = fresh.id;
        *write_recover(&self.chat_messages) = Arc::new(Vec::new());
        let fresh_id = read_recover(&self.current_conversation_id).clone();
        self.refresh_saved_conversation(&fresh_id);
        *write_recover(&self.active_route) = AppRoute::Chat;
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn select_conversation(&self, id: &str) {
        if let Ok(Some(conv)) = self.conversations_db.get_conversation(id) {
            let prev_id = read_recover(&self.current_conversation_id).clone();
            if prev_id != id {
                self.end_voice_session();
            }
            sync_pinned_notes_on_switch(
                &self.conversations_db,
                &self.pinned_notes,
                Some(&prev_id),
                id,
            );
            self.settings.set_current_conversation_id(id);
            *write_recover(&self.current_conversation_id) = id.to_string();
            *write_recover(&self.chat_messages) =
                Arc::new(conv.messages.iter().map(|m| m.to_chat_message()).collect());
            *write_recover(&self.active_route) = AppRoute::Chat;
            let _ = self.ui_tx.send(UiNotification::Refresh);
        }
    }

    #[allow(dead_code)]
    pub fn set_conversation_archived(&self, conv_id: &str, archived: bool) {
        if let Err(e) = self
            .conversations_db
            .set_conversation_archived(conv_id, archived)
        {
            self.report_db_error("set conversation archived", &e);
        }
        self.refresh_saved_conversation(conv_id);
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    #[allow(dead_code)]
    pub fn current_pinned_notes(&self) -> String {
        lock_recover(&self.pinned_notes).clone()
    }

    #[allow(dead_code)]
    pub fn set_current_pinned_notes(&self, notes: &str) {
        let conv_id = read_recover(&self.current_conversation_id).clone();
        *lock_recover(&self.pinned_notes) = notes.to_string();
        if let Err(e) = self.conversations_db.set_pinned_notes(&conv_id, notes) {
            self.report_db_error("set pinned notes", &e);
        }
        write_recover(&self.session_system_prompts).remove(&conv_id);
        self.refresh_saved_conversation(&conv_id);
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    #[allow(dead_code)]
    pub fn record_ui_issue(&self, issue: impl Into<String>) {
        let conv_id = read_recover(&self.current_conversation_id).clone();
        self.record_ui_issue_for(&conv_id, issue);
    }

    pub fn record_ui_issue_for(&self, conv_id: &str, issue: impl Into<String>) {
        write_recover(&self.last_ui_issues).append(conv_id, &issue.into());
    }

    /// S23: surface a conversation-store write/read failure instead of
    /// silently swallowing it. Callers keep their existing cache/UI
    /// refresh logic (no rollback) — only visibility changes.
    fn report_db_error(&self, what: &str, err: &dyn std::fmt::Display) {
        tracing::warn!(what = %what, error = %err, "conversation store error");
        *write_recover(&self.last_db_issue) =
            Some("Couldn't save your changes. Please try again.".to_string());
    }

    /// S30: current DB-failure banner text (Chat), if any.
    pub fn db_issue(&self) -> Option<String> {
        read_recover(&self.last_db_issue).clone()
    }

    pub fn clear_db_issue(&self) {
        *write_recover(&self.last_db_issue) = None;
    }

    pub fn record_widget_report(&self, report: impl Into<String>) {
        let conv_id = read_recover(&self.current_conversation_id).clone();
        self.record_widget_report_for(&conv_id, report);
    }

    pub fn record_widget_report_for(&self, conv_id: &str, report: impl Into<String>) {
        write_recover(&self.last_widget_report).append(conv_id, &report.into());
    }

    /// S17: targeted cache refresh for one conversation (replaces the
    /// O(all-conversations) reload after single-row mutations).
    /// Re-sorts with the storage ORDER BY (pinned DESC, updatedAt
    /// DESC, createdAt DESC, id ASC). Store errors keep the cache.
    pub fn refresh_saved_conversation(&self, id: &str) {
        match self.conversations_db.get_conversation(id) {
            Ok(Some(fresh)) => {
                let mut guard = write_recover(&self.saved_conversations);
                let vec = Arc::make_mut(&mut guard);
                if let Some(slot) = vec.iter_mut().find(|c| c.id == id) {
                    *slot = fresh;
                } else {
                    vec.push(fresh);
                }
                sort_conversations(vec);
            }
            Ok(None) => {
                let mut guard = write_recover(&self.saved_conversations);
                Arc::make_mut(&mut guard).retain(|c| c.id != id);
            }
            Err(e) => {
                self.report_db_error("refresh conversation cache", &e);
            }
        }
    }

    pub fn rename_conversation(&self, id: &str, new_title: &str) {
        let trimmed = new_title.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Err(e) = self.conversations_db.rename_conversation(id, trimmed) {
            self.report_db_error("rename conversation", &e);
        }
        self.refresh_saved_conversation(id);
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn toggle_pin_conversation(&self, id: &str) {
        let cur_pinned = self.is_conversation_pinned(id);
        if let Err(e) = self
            .conversations_db
            .set_conversation_pinned(id, !cur_pinned)
        {
            self.report_db_error("toggle conversation pinned", &e);
        }
        self.refresh_saved_conversation(id);
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn is_conversation_pinned(&self, id: &str) -> bool {
        read_recover(&self.saved_conversations)
            .iter()
            .find(|c| c.id == id)
            .is_some_and(|c| c.pinned)
    }

    pub fn set_conversation_folder(&self, id: &str, folder_id: Option<&str>) {
        if let Err(e) = self.conversations_db.set_conversation_folder(id, folder_id) {
            self.report_db_error("set conversation folder", &e);
        }
        self.refresh_saved_conversation(id);
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn folders(&self) -> Vec<ConversationFolder> {
        self.settings.folders()
    }

    pub fn upsert_folder(&self, folder: ConversationFolder) {
        self.settings.upsert_folder(folder);
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn delete_folder(&self, folder_id: &str) {
        // Unassign any conversations in this folder first
        let to_clear: Vec<String> = read_recover(&self.saved_conversations)
            .iter()
            .filter(|c| c.folder_id.as_deref() == Some(folder_id))
            .map(|c| c.id.clone())
            .collect();
        for cid in &to_clear {
            if let Err(e) = self.conversations_db.set_conversation_folder(cid, None) {
                self.report_db_error("clear conversation folder on folder delete", &e);
            }
        }
        let _ = self.settings.delete_folder(folder_id);
        if read_recover(&self.selected_folder_id).as_deref() == Some(folder_id) {
            *write_recover(&self.selected_folder_id) = None;
        }
        for cid in &to_clear {
            self.refresh_saved_conversation(cid);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn search_conversations(&self, query: &str) -> Vec<Conversation> {
        if query.trim().is_empty() {
            return read_recover(&self.saved_conversations).as_ref().clone();
        }
        self.conversations_db
            .search_conversations(query)
            .unwrap_or_default()
    }

    #[allow(dead_code)]
    pub fn reload_local_llama_config(&self) {
        let cfg = local_llama_config_from_settings(
            &self.settings.local_engine_launch_config(),
            &self.data_dir,
        );
        self.local_llama.update_config(cfg);
        self.local_llama
            .set_basalt_exe_path(self.settings.basalt_exe_path());
        self.local_llama
            .set_safetensors_runtime_cmd(self.settings.safetensors_runtime_cmd());
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn speak_message(self: &Arc<Self>, msg_id: String, text: String) {
        if self.capture.waiting.load(Ordering::SeqCst)
            || (self.voice_mode() && self.capture.user_has_floor())
        {
            return;
        }
        // A manually replayed message outside an active turn must not become a dictated prompt.
        if self.capture.hands_free.load(Ordering::SeqCst)
            && !self.capture.turn_dispatched.load(Ordering::SeqCst)
            && !self.capture.processing.load(Ordering::SeqCst)
            && !self.is_streaming.load(Ordering::SeqCst)
        {
            self.end_voice_session();
        }
        let owner = write_recover(&self.is_speaking_msg_id);
        if self.capture.waiting.load(Ordering::SeqCst) {
            return;
        }
        self.speak_with_slot(owner, msg_id, text);
    }

    pub(crate) fn speak_with_slot(
        self: &Arc<Self>,
        mut owner: std::sync::RwLockWriteGuard<'_, Option<String>>,
        msg_id: String,
        text: String,
    ) {
        let preview_clean = gestu_win::tts::prepare_conversational_speech(&text);
        if preview_clean.trim().is_empty() {
            return;
        }
        self.speech_epoch.send_modify(|v| *v = v.wrapping_add(1));
        let mut cancel_rx = self.speech_epoch.subscribe();
        let my_epoch = *cancel_rx.borrow();
        self.tts.stop_playback();
        *owner = Some(msg_id.clone());
        drop(owner);
        let conversational = self.voice_mode();
        if conversational {
            self.capture.playback_started();
            if self.is_dictating.load(Ordering::SeqCst) {
                if self.capture.persistent_mic.load(Ordering::SeqCst) {
                    if !self.stt.enter_commands_mode()
                        && std::env::var("GESTU_FAKE_STT").as_deref() != Ok("1")
                    {
                        self.end_voice_session();
                        let _ = self.ui_tx.send(UiNotification::StatusMessage(
                            "Voice microphone disconnected.".into(),
                        ));
                        return;
                    }
                } else {
                    // A one-shot Windows recognizer cannot filter playback as commands.
                    self.dictation_generation.fetch_add(1, Ordering::SeqCst);
                    self.is_dictating.store(false, Ordering::SeqCst);
                    self.stt.stop();
                }
            }
        }
        write_recover(&self.voice_live_status).clear();
        let voice = {
            let v = self.speech_voice();
            if v.trim().is_empty() { None } else { Some(v) }
        };
        let speed = self.settings.tts_speed();
        let pitch = self.settings.tts_pitch();
        let sherpa_req = self.active_sherpa_request();
        let _ = self.ui_tx.send(UiNotification::Refresh);

        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let spoken = preview_clean;
            let owns_audio = || *this.speech_epoch.borrow() == my_epoch
                && read_recover(&this.is_speaking_msg_id).as_deref() == Some(msg_id.as_str());
            if !owns_audio() { return; }
            if spoken.trim().is_empty() {
                this.finish_playback(&msg_id, my_epoch);
                return;
            }
            *write_recover(&this.voice_live_status) = spoken.clone();
            let _ = this.ui_tx.send(UiNotification::Refresh);
            let res = if let Some(req) = sherpa_req {
                this.tts.speak_with_sherpa(&spoken, &req).await
            } else {
                this.tts
                    .speak_with_model(&spoken, voice.as_deref(), speed, pitch, None)
                    .await
            };
            if !owns_audio() { return; }
            if let Err(error) = res {
                let _ = this.ui_tx.send(UiNotification::StatusMessage(error));
                this.finish_playback(&msg_id, my_epoch);
                return;
            }
            // Cancellation already stopped the old child. A stale completion
            // must not stop the new speaker or reopen its microphone.
            loop {
                tokio::select! {
                    _ = cancel_rx.changed() => return,
                    _ = tokio::time::sleep(Duration::from_millis(if conversational { 12 } else { 120 })) => {}
                }
                if *cancel_rx.borrow() != my_epoch { return; }
                if !this.tts.is_speaking() {
                    if this.tts.take_failure() {
                        let _ = this.ui_tx.send(UiNotification::StatusMessage(
                            "Speech playback failed. Check the output device or switch voices in Settings.".into()));
                    }
                    this.finish_playback(&msg_id, my_epoch);
                    return;
                }
            }
        });
    }

    fn finish_playback(self: &Arc<Self>, msg_id: &str, epoch: u64) {
        {
            let mut owner = write_recover(&self.is_speaking_msg_id);
            if *self.speech_epoch.borrow() != epoch || owner.as_deref() != Some(msg_id) {
                return;
            }
            *owner = None;
            write_recover(&self.voice_live_status).clear();
        }
        self.hand_back_voice();
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    /// Stop only the speech. Keep an active conversation ready for a follow-up.
    pub fn stop_speaking(self: &Arc<Self>) {
        self.cancel_playback();
        self.hand_back_voice();
    }

    pub(crate) fn cancel_playback(&self) {
        self.speech_epoch.send_modify(|v| *v = v.wrapping_add(1));
        self.tts.stop();
        *write_recover(&self.is_speaking_msg_id) = None;
        write_recover(&self.voice_live_status).clear();
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn toggle_dictation(self: &Arc<Self>) {
        let generation = self.dictation_generation.fetch_add(1, Ordering::SeqCst) + 1;
        if self.is_dictating.load(Ordering::SeqCst) {
            self.stt.stop();
            self.is_dictating.store(false, Ordering::SeqCst);
            *write_recover(&self.dictation_partial) = String::new();
            let _ = self.ui_tx.send(UiNotification::Refresh);
            return;
        }

        let hands_free = self.capture.hands_free.load(Ordering::SeqCst);
        let voice_on = self.voice_mode();
        let pack_ready = self.speech_pack.ready.load(Ordering::Acquire);
        let stt_mode = if hands_free {
            gestu_win::stt::SttSessionMode::HandsFree
        } else if voice_on && pack_ready {
            gestu_win::stt::SttSessionMode::VoiceChat
        } else {
            gestu_win::stt::SttSessionMode::Once
        };
        self.capture.persistent_mic.store(
            stt_mode != gestu_win::stt::SttSessionMode::Once,
            Ordering::SeqCst,
        );
        self.capture.ready.store(false, Ordering::SeqCst);
        self.capture.processing.store(false, Ordering::SeqCst);
        self.capture.turn_dispatched.store(false, Ordering::SeqCst);
        self.is_dictating.store(true, Ordering::SeqCst);
        *write_recover(&self.dictation_partial) = "Starting microphone…".into();
        let _ = self.ui_tx.send(UiNotification::Refresh);

        // Test hook: with GESTU_FAKE_STT=1 the microphone is never opened; utterances arrive
        // through the debug server (`voice_say`), so the conversation loop can be checked end to
        // end without a live mic.
        if std::env::var("GESTU_FAKE_STT").as_deref() == Ok("1") {
            self.capture.ready.store(true, Ordering::SeqCst);
            *write_recover(&self.dictation_partial) = "Listening...".into();
            return;
        }

        let this = Arc::clone(self);
        let _guard = self.runtime.enter();
        let listen_cfg = self.sherpa_listen_config();
        let res = self.stt.start_session_with_config(
            Arc::new(move |ev| {
                if this.dictation_generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                match ev {
                    SttEvent::Level(level) => {
                        if this.capture.ready.load(Ordering::Relaxed)
                            && !this.capture.waiting.load(Ordering::Relaxed)
                        {
                            this.capture.meter.update(level);
                        }
                    }
                    SttEvent::Ready | SttEvent::Awake => {
                        // A delayed RESUME acknowledgement can arrive after a newer reply
                        // already entered command mode. Preserve its pending handoff.
                        if this.voice_mode() && read_recover(&this.is_speaking_msg_id).is_some() {
                            return;
                        }
                        let was_waiting = this.capture.waiting.load(Ordering::SeqCst);
                        if ev == SttEvent::Awake {
                            this.voice_silent_restarts.store(0, Ordering::SeqCst);
                        }
                        this.capture.mark_ready(ev == SttEvent::Awake);
                        if ev == SttEvent::Awake && was_waiting {
                            // User woke Gestu from standby with a hotword: jump straight into Chat view!
                            this.home.expanded.store(false, Ordering::Relaxed);
                            *write_recover(&this.active_route) = AppRoute::Chat;
                        }
                        *write_recover(&this.dictation_partial) =
                            if this.capture.barge_in.load(Ordering::SeqCst) {
                                "Listening for your next command…".into()
                            } else {
                                "Listening...".into()
                            };
                        // A noise burst can produce PROCESSING followed by READY with no FINAL.
                        let _ = this.ui_tx.send(UiNotification::Refresh);
                    }
                    SttEvent::Processing => {
                        if this.voice_mode() && read_recover(&this.is_speaking_msg_id).is_some() {
                            return;
                        }
                        this.capture.mark_processing();
                        *write_recover(&this.dictation_partial) = "Transcribing…".into();
                        let _ = this.ui_tx.send(UiNotification::Refresh);
                    }
                    SttEvent::Idle | SttEvent::Sleep => {
                        let explicit = ev == SttEvent::Sleep;
                        {
                            let owner = write_recover(&this.is_speaking_msg_id);
                            // COMMANDS might already be on its way to the idle recognizer.
                            if !explicit && owner.is_some() {
                                return;
                            }
                            this.capture.enter_standby(explicit);
                        }
                        write_recover(&this.dictation_partial).clear();
                        if explicit {
                            this.cancel_playback();
                        } else {
                            let _ = this.ui_tx.send(UiNotification::Refresh);
                        }
                    }
                    SttEvent::Interrupt => {
                        this.interrupt_and_listen();
                    }
                    SttEvent::FollowUp(text) => {
                        this.take_spoken_interruption(&text);
                    }
                    SttEvent::End => this.handle_stt_end(false),
                    SttEvent::Mute => this.handle_stt_end(true),
                    SttEvent::Partial(text) => {
                        if this.voice_mode() && read_recover(&this.is_speaking_msg_id).is_some() {
                            return;
                        }
                        this.capture
                            .hearing_user
                            .store(!text.trim().is_empty(), Ordering::SeqCst);
                        *write_recover(&this.dictation_partial) = text;
                        let _ = this.ui_tx.send(UiNotification::Refresh);
                    }
                    SttEvent::Final(text) => {
                        this.capture.hearing_user.store(false, Ordering::SeqCst);
                        this.voice_silent_restarts.store(0, Ordering::SeqCst);
                        this.capture.processing.store(false, Ordering::SeqCst);
                        *write_recover(&this.dictation_partial) = String::new();
                        if !text.trim().is_empty() && !this.voice_take_utterance(&text) {
                            let _ = this.ui_tx.send(UiNotification::DictationText(text));
                        }
                        let _ = this.ui_tx.send(UiNotification::Refresh);
                    }
                    SttEvent::Error(err) => {
                        this.handle_stt_error(&err);
                    }
                    SttEvent::Stopped => {
                        this.handle_stt_stopped();
                    }
                }
            }),
            listen_cfg.as_ref(),
            stt_mode,
        );

        if let Err(err) = res {
            self.handle_stt_error(&err);
        }
    }

    pub fn dismiss_quota_lockout(&self) {
        *write_recover(&self.quota_lockout) = None;
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn toggle_dry_run(&self) {
        let next = !self.settings.dry_run_mode();
        self.settings.set_dry_run_mode(next);
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    #[allow(dead_code)]
    pub fn toggle_total_privacy(&self) {
        let next = !self.settings.total_privacy_mode();
        self.settings.set_total_privacy_mode(next);
        self.relay_control.request();
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    /// Whether a paid capability is currently locked on the user's plan.
    pub fn is_feature_locked(&self, feature: gestu_llm::pro::ProFeature) -> bool {
        gestu_llm::pro::is_feature_locked_now(feature, &self.settings)
    }

    /// Whether Full-Access / Turbo mode is both enabled and permitted on the user's plan.
    pub fn is_full_access_effective(&self) -> bool {
        self.settings.is_full_access_mode()
            && !self.is_feature_locked(gestu_llm::pro::ProFeature::FullAccessMode)
    }

    /// Sends the standard upgrade status message when a locked feature is attempted in the UI.
    pub fn notify_feature_locked(&self, feature: gestu_llm::pro::ProFeature) {
        let _ = self
            .ui_tx
            .send(UiNotification::StatusMessage(feature.locked_message()));
    }

    #[allow(dead_code)]
    pub fn disable_full_access(&self) {
        set_pm_turbo(self, false);
    }

    /// The turn runtime for `conversation_id`, created on first use.
    /// Same id always yields the same `Arc` (see `turn_runtime.rs`).
    pub fn runtime_for(&self, conversation_id: &str) -> Arc<TurnRuntime> {
        crate::turn_runtime::runtime_for(&self.turn_runtimes, conversation_id)
    }

    /// The turn runtime of the currently active conversation — the one
    /// the legacy global chat UI fields (`is_streaming`, `stream_text`,
    /// ...) delegate to.
    pub fn active_runtime(&self) -> Arc<TurnRuntime> {
        let conv_id = crate::turn_runtime::read_recover(&self.current_conversation_id).clone();
        self.runtime_for(&conv_id)
    }

    pub fn stream_elapsed_secs(&self) -> Option<f32> {
        self.active_runtime().stream_elapsed_secs()
    }

    #[allow(dead_code)]
    pub fn delete_conversation(&self, id: &str) {
        self.clear_compaction_checkpoint(id);
        write_recover(&self.session_system_prompts).remove(id);
        if let Err(e) = self.conversations_db.delete_conversation(id) {
            self.report_db_error("delete conversation", &e);
        }
        let was_current = *read_recover(&self.current_conversation_id) == id;
        match self.conversations_db.list_conversations() {
            Ok(list) => {
                *write_recover(&self.saved_conversations) = Arc::new(list);
            }
            Err(e) => {
                self.report_db_error("reload conversation list after delete", &e);
            }
        }
        if was_current {
            if let Some(first) = read_recover(&self.saved_conversations).first().cloned() {
                self.select_conversation(&first.id);
            } else {
                self.new_conversation();
            }
        } else {
            let _ = self.ui_tx.send(UiNotification::Refresh);
        }
    }

    pub fn delete_conversation_with_undo(self: &Arc<Self>, id: &str) {
        let snapshot = self.conversations_db.get_conversation(id).ok().flatten();
        let was_current = *read_recover(&self.current_conversation_id) == id;
        self.delete_conversation(id);

        if let Some(conv) = snapshot {
            let token = self.undo_token_seq.fetch_add(1, Ordering::SeqCst);
            *lock_recover(&self.pending_undo_delete) = Some(PendingUndoDelete {
                conversation: conv,
                was_current,
                expires_at: Instant::now() + UNDO_DELETE_DURATION,
                token,
            });
            let this = Arc::clone(self);
            self.runtime.spawn(async move {
                tokio::time::sleep(UNDO_DELETE_DURATION).await;
                let cleared = {
                    let mut guard = lock_recover(&this.pending_undo_delete);
                    if guard.as_ref().is_some_and(|p| p.token == token) {
                        *guard = None;
                        true
                    } else {
                        false
                    }
                };
                if cleared {
                    let _ = this.ui_tx.send(UiNotification::Refresh);
                }
            });
            let _ = self.ui_tx.send(UiNotification::Refresh);
        }
    }

    pub fn undo_last_delete(&self) {
        let pending = lock_recover(&self.pending_undo_delete).take();
        if let Some(item) = pending
            && Instant::now() <= item.expires_at
        {
            let id = item.conversation.id.clone();
            if let Err(e) = self
                .conversations_db
                .upsert_conversation(&item.conversation)
            {
                self.report_db_error("undo conversation delete", &e);
            }
            match self.conversations_db.list_conversations() {
                Ok(list) => {
                    *write_recover(&self.saved_conversations) = Arc::new(list);
                }
                Err(e) => {
                    self.report_db_error("reload conversation list after undo delete", &e);
                }
            }
            if item.was_current {
                self.select_conversation(&id);
            } else {
                let _ = self.ui_tx.send(UiNotification::Refresh);
            }
        }
    }

    pub fn active_undo_delete_title(&self) -> Option<String> {
        let mut guard = lock_recover(&self.pending_undo_delete);
        if let Some(item) = guard.as_ref() {
            if Instant::now() <= item.expires_at {
                return Some(if item.conversation.title.trim().is_empty() {
                    "Untitled chat".to_string()
                } else {
                    item.conversation.title.clone()
                });
            }
            *guard = None;
        }
        None
    }

    #[allow(dead_code)]
    pub fn export_conversation_markdown(&self, id: &str) -> Result<PathBuf, String> {
        let conv = self
            .conversations_db
            .get_conversation(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Conversation not found".to_string())?;
        let md = ConversationStore::export_markdown(&conv);
        let out_dir = resolved_gestu_workspace();
        let out_path = out_dir.join(format!(
            "gestu-chat-{}.md",
            &conv.id[..8.min(conv.id.len())]
        ));
        std::fs::write(&out_path, md).map_err(|e| e.to_string())?;
        Ok(out_path)
    }

    pub fn export_conversation_markdown_to_path(
        &self,
        id: &str,
        out_path: &std::path::Path,
    ) -> Result<(), String> {
        let conv = self
            .conversations_db
            .get_conversation(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Conversation not found".to_string())?;
        let md = ConversationStore::export_markdown(&conv);
        std::fs::write(out_path, md).map_err(|e| e.to_string())
    }

    pub fn add_attachment_from_image_bytes(
        &self,
        bytes: &[u8],
        file_name: Option<String>,
    ) -> Result<(), String> {
        let img = image::load_from_memory(bytes).map_err(|e| format!("Invalid image: {e}"))?;
        let resized = if img.width() > 1920 || img.height() > 1920 {
            img.resize(1920, 1920, image::imageops::FilterType::CatmullRom)
        } else {
            img
        };
        let rgb = resized.to_rgb8();
        let mut out = Cursor::new(Vec::new());
        JpegEncoder::new_with_quality(&mut out, 86)
            .encode_image(&rgb)
            .map_err(|e| format!("JPEG encode: {e}"))?;
        let final_bytes = out.into_inner();
        let att = Attachment {
            size_bytes: final_bytes.len() as i64,
            data: BASE64.encode(final_bytes),
            mime_type: "image/jpeg".to_string(),
            file_name: file_name.or_else(|| Some("pasted-image.jpg".to_string())),
            uri: None,
        };
        write_recover(&self.pending_attachments).push(att);
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(())
    }

    pub fn gpui_image_for_attachment(&self, att: &Attachment) -> Option<Arc<gpui_kit::Image>> {
        if !gestu_llm::messages::is_raster_image_mime(&att.mime_type) || att.data.is_empty() {
            return None;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        att.mime_type.hash(&mut hasher);
        att.data.hash(&mut hasher);
        let key = hasher.finish();

        if let Some(cached) = lock_recover(&self.image_cache).get(&key) {
            return Some(Arc::clone(cached));
        }

        let bytes = BASE64.decode(&att.data).ok()?;
        let fmt = match att.mime_type.to_ascii_lowercase().as_str() {
            "image/png" => gpui_kit::ImageFormat::Png,
            "image/webp" => gpui_kit::ImageFormat::Webp,
            "image/gif" => gpui_kit::ImageFormat::Gif,
            "image/bmp" => gpui_kit::ImageFormat::Bmp,
            _ => gpui_kit::ImageFormat::Jpeg,
        };
        let img = Arc::new(gpui_kit::Image::from_bytes(fmt, bytes));
        let mut cache = lock_recover(&self.image_cache);
        if cache.len() > 128 {
            cache.clear();
        }
        cache.insert(key, Arc::clone(&img));
        Some(img)
    }

    pub fn add_attachment_from_path(&self, path: &std::path::Path) -> Result<(), String> {
        let bytes = std::fs::read(path).map_err(|e| format!("Failed to read file: {e}"))?;
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string);
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let (mime, final_bytes) = if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "bmp")
        {
            let img = image::load_from_memory(&bytes).map_err(|e| format!("Invalid image: {e}"))?;
            let resized = if img.width() > 1920 || img.height() > 1920 {
                img.resize(1920, 1920, image::imageops::FilterType::CatmullRom)
            } else {
                img
            };
            let rgb = resized.to_rgb8();
            let mut out = Cursor::new(Vec::new());
            JpegEncoder::new_with_quality(&mut out, 86)
                .encode_image(&rgb)
                .map_err(|e| format!("JPEG encode: {e}"))?;
            ("image/jpeg".to_string(), out.into_inner())
        } else if let Some(doc_mime) = gestu_llm::documents::mime_type_for_extension(&ext) {
            (doc_mime.to_string(), bytes)
        } else if matches!(
            ext.as_str(),
            "txt"
                | "md"
                | "rs"
                | "kt"
                | "py"
                | "js"
                | "ts"
                | "json"
                | "toml"
                | "yaml"
                | "yml"
                | "xml"
                | "html"
                | "css"
                | "csv"
                | "log"
        ) {
            ("text/plain".to_string(), bytes)
        } else {
            ("application/octet-stream".to_string(), bytes)
        };

        let att = Attachment {
            size_bytes: final_bytes.len() as i64,
            data: BASE64.encode(final_bytes),
            mime_type: mime,
            file_name,
            uri: Some(path.display().to_string()),
        };
        write_recover(&self.pending_attachments).push(att);
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(())
    }

    pub fn remove_pending_attachment(&self, idx: usize) {
        let mut guard = write_recover(&self.pending_attachments);
        if idx < guard.len() {
            guard.remove(idx);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    /// Cancel the ACTIVE conversation's turn. (Legacy global-chat
    /// behaviour: the UI stop button only ever targets what it shows.)
    pub fn stop_streaming(&self) {
        gestu_llm::control::interrupt();
        let conv_id = crate::turn_runtime::read_recover(&self.current_conversation_id).clone();
        self.active_runtime().cancel();
        if self.harness.is_agent_running() {
            self.harness_runtime().cancel();
            self.harness.mark_desktop_paused(true);
            self.harness.set_agent_running(false);
        }
        gestu_tools::subagent::SubagentManager::global()
            .kill_for_conversation(&conv_id, &self.data_dir);
        self.cancel_playback();
    }

    pub fn harness_runtime(&self) -> Arc<TurnRuntime> {
        self.runtime_for(HARNESS_RUNTIME_ID)
    }

    /// Sends a direct follow-up prompt to an existing subagent from the right-side Agents panel.
    pub fn send_subagent_followup(self: &Arc<Self>, agent_id: String, message: String) {
        let trimmed = message.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let Some(runner) = gestu_tools::subagent::global_subagent_runner() else {
            return;
        };
        let data_dir = self.data_dir.clone();
        self.runtime.spawn(async move {
            let _ = gestu_tools::subagent::SubagentManager::global()
                .send_message(runner, &agent_id, trimmed, None, None, false, data_dir, false)
                .await;
        });
    }

    /// Immediately interrupt and cancel an in-flight Harness agent turn (including live desktop
    /// control leases).
    pub fn stop_harness_turn(&self) {
        gestu_llm::control::interrupt();
        self.harness_runtime().cancel();
        self.harness.set_agent_running(false);
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    /// Cancel a dispatch's in-flight turn by task id (Projects screen
    /// "Stop job"). Loads the task, then fires the cancel signal on
    /// its conversation's `TurnRuntime` (same `cancel()` Chat stop
    /// uses). Returns `true` iff the task was found, running or not —
    /// the UI only shows the button for `Running` tasks, which by
    /// then have a linked `conversation_id` and a cancel sender.
    ///
    /// No status write here: a user cancel makes the engine return
    /// `Err(LlmError::Cancelled)` (gestu-llm engine turn loop), which
    /// `run_dispatch_inner` settles as `Err` -> `WorkTaskStatus::Failed`,
    /// so the task never stays `Running` forever.
    pub fn cancel_dispatch(&self, task_id: &str) -> bool {
        let task = match self.conversations_db.get_work_task(task_id) {
            Ok(Some(task)) => task,
            _ => return false,
        };
        if let Some(conv_id) = task.conversation_id.as_deref() {
            self.runtime_for(conv_id).cancel();
            gestu_tools::subagent::SubagentManager::global()
                .kill_for_conversation(conv_id, &self.data_dir);
        }
        true
    }

    pub fn submit_ui_callback(self: &Arc<Self>, event: String, fields: HashMap<String, String>) {
        let mut pairs: Vec<(&String, &String)> = fields.iter().collect();
        pairs.sort_by(|a, b| a.0.cmp(b.0));
        let summary = if pairs.is_empty() {
            format!("[UI Action: {event}]")
        } else {
            let joined = pairs
                .into_iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("[UI Action: {event}] {joined}")
        };
        self.send_user_message(summary);
    }

    pub fn send_user_message(self: &Arc<Self>, raw_text: String) {
        self.send_message(raw_text, false);
    }

    pub fn send_composer_message(self: &Arc<Self>, raw_text: String) {
        self.send_message(raw_text, true);
    }

    fn append_local_system_note(&self, conv_id: &str, text: String) {
        let msg = ChatMessage {
            id: Uuid::new_v4().to_string(),
            role: ChatRole::Assistant,
            parts: vec![MessagePart::Text(text)],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: true,
            responses_id: None,
            timestamp_epoch_ms: Utc::now().timestamp_millis(),
            stat: None,
            created_files: Vec::new(),
        };
        let next_idx = {
            let mut guard = write_recover(&self.chat_messages);
            let list = Arc::make_mut(&mut *guard);
            list.push(msg.clone());
            (list.len() - 1) as i64
        };
        let _ = self
            .conversations_db
            .upsert_message(conv_id, next_idx, &msg.to_persisted());
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    fn spawn_workspace_checkpoint(self: &Arc<Self>, label: String) {
        let ctrl = Arc::clone(self);
        self.runtime.spawn_blocking(move || {
            ctrl.capture_workspace_checkpoint(&label);
        });
    }

    fn capture_workspace_checkpoint(&self, label: &str) {
        const MAX_CHECKPOINT_FILES: usize = 64;
        const MAX_SINGLE_FILE_BYTES: u64 = 512 * 1024;
        const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;
        const MAX_CHECKPOINTS: usize = 5;

        let ws = self.harness.workspace_root();
        let Ok(repo) = gestu_tools::git::top_level(&ws) else {
            return;
        };
        // Tracked-only porcelain status avoids multi-second scans across large monorepos
        // containing thousands of untracked build artifacts.
        let porcelain = gestu_tools::git::status_porcelain_tracked(&repo).unwrap_or_default();
        if porcelain.len() > 256 {
            return;
        }
        let mut dirty_files: HashMap<PathBuf, Option<Vec<u8>>> = HashMap::new();
        let untracked_before: std::collections::HashSet<PathBuf> =
            std::collections::HashSet::new();
        let mut total_bytes: usize = 0;
        for line in porcelain.into_iter().take(MAX_CHECKPOINT_FILES) {
            if line.len() < 4 {
                continue;
            }
            let rel = line[3..].trim().trim_matches('"');
            let full = repo.join(rel);
            if let Ok(meta) = std::fs::metadata(&full)
                && meta.is_file()
                && meta.len() <= MAX_SINGLE_FILE_BYTES
                && total_bytes.saturating_add(meta.len() as usize) <= MAX_TOTAL_BYTES
                && let Ok(bytes) = std::fs::read(&full)
            {
                total_bytes = total_bytes.saturating_add(bytes.len());
                dirty_files.insert(full, Some(bytes));
            } else if !full.exists() {
                dirty_files.insert(full, None);
            }
        }
        let cp = TurnFileCheckpoint {
            label: label.chars().take(60).collect(),
            repo_root: repo,
            dirty_files,
            untracked_before,
        };
        let mut stack = lock_recover(&self.turn_checkpoints);
        stack.push(cp);
        while stack.len() > MAX_CHECKPOINTS {
            stack.remove(0);
        }
    }

    pub fn rewind_last_checkpoint(&self) -> Result<String, String> {
        let cp = lock_recover(&self.turn_checkpoints)
            .pop()
            .ok_or_else(|| "No workspace checkpoint available to rewind.".to_string())?;
        let repo = &cp.repo_root;
        let current_porcelain = gestu_tools::git::status_porcelain(repo).unwrap_or_default();
        let mut restored = Vec::new();
        let mut removed = Vec::new();

        for line in current_porcelain {
            if line.len() < 4 {
                continue;
            }
            let code = &line[..2];
            let rel = line[3..].trim().trim_matches('"');
            let full = repo.join(rel);
            if code == "??" {
                if !cp.untracked_before.contains(&full) && full.is_file() {
                    if std::fs::remove_file(&full).is_ok() {
                        removed.push(rel.to_string());
                    }
                } else if let Some(Some(prev_bytes)) = cp.dirty_files.get(&full)
                    && std::fs::write(&full, prev_bytes).is_ok()
                {
                    restored.push(rel.to_string());
                }
            } else if let Some(prev) = cp.dirty_files.get(&full) {
                match prev {
                    Some(prev_bytes) => {
                        if std::fs::write(&full, prev_bytes).is_ok() {
                            restored.push(rel.to_string());
                        }
                    }
                    None => {
                        if std::fs::remove_file(&full).is_ok() {
                            removed.push(rel.to_string());
                        }
                    }
                }
            } else {
                // File was clean at checkpoint time -> restore from git HEAD.
                let status = std::process::Command::new("git")
                    .args(["checkout", "HEAD", "--", rel])
                    .current_dir(repo)
                    .status();
                if status.is_ok_and(|s| s.success()) {
                    restored.push(rel.to_string());
                }
            }
        }
        // Also restore any file that was dirty at checkpoint time and was deleted during the turn.
        for (full, prev) in &cp.dirty_files {
            if !full.exists()
                && let Some(prev_bytes) = prev
            {
                if let Some(parent) = full.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if std::fs::write(full, prev_bytes).is_ok() {
                    let rel = full
                        .strip_prefix(repo)
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|_| full.display().to_string());
                    restored.push(rel);
                }
            }
        }
        self.harness.reload_workspace_metadata();
        Ok(format!(
            "Rewound workspace `{}` to pre-turn checkpoint (\"{}\"): {} file(s) restored, {} newly created file(s) removed.{}{}",
            repo.display(),
            cp.label,
            restored.len(),
            removed.len(),
            if restored.is_empty() {
                String::new()
            } else {
                format!("\n- Restored: {}", restored.join(", "))
            },
            if removed.is_empty() {
                String::new()
            } else {
                format!("\n- Removed: {}", removed.join(", "))
            },
        ))
    }

    fn send_message(self: &Arc<Self>, raw_text: String, from_composer: bool) {
        let mut trimmed = raw_text.trim().to_string();
        // S1b: the streaming guard + steering queue live on the ACTIVE
        // conversation's runtime, so another conversation's turn no
        // longer blocks (or receives steering meant for) this one.
        let conv_id = crate::turn_runtime::read_recover(&self.current_conversation_id).clone();
        let turn_rt = self.runtime_for(&conv_id);
        if turn_rt.is_active() {
            if !trimmed.is_empty() {
                turn_rt.steering_queue.enqueue(trimmed);
                let count = turn_rt
                    .pending_steering_count
                    .fetch_add(1, Ordering::SeqCst)
                    + 1;
                turn_rt.set_status(format!("Steering queued ({count})..."));
                let _ = self.ui_tx.send(UiNotification::Refresh);
            }
            return;
        }

        // Handle instant built-in Chat slash commands before checking provider/sending to LLM.
        if trimmed.starts_with('/') {
            let mut parts = trimmed.splitn(2, char::is_whitespace);
            let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
            let rest = parts.next().unwrap_or("").trim();
            match cmd.as_str() {
                "/clear" => {
                    let _ = self.ui_tx.send(UiNotification::NewChat);
                    return;
                }
                "/browser" => {
                    self.settings.set_browser_engine("webview2");
                    let target = (!rest.is_empty()).then_some(rest);
                    if crate::browser_pane::open_detached(target) {
                        let shown = crate::browser_pane::current_url();
                        self.append_local_system_note(
                            &conv_id,
                            format!("Opened built-in Gestu Browser (WebView2) at `{shown}`."),
                        );
                    } else {
                        self.append_local_system_note(
                            &conv_id,
                            format!("Could not open URL `{rest}` in Gestu Browser (only http/https/localhost/about:blank allowed)."),
                        );
                    }
                    return;
                }
                "/chrome" => {
                    self.settings.set_browser_engine("chrome_cdp");
                    let port = self.settings.chrome_debug_port();
                    let custom_exe = self.settings.chrome_exe_path();
                    let data_dir = self.data_dir.clone();
                    let initial_url = (!rest.is_empty()).then(|| rest.to_string());
                    let this = Arc::clone(self);
                    let conv = conv_id.clone();
                    self.runtime.spawn(async move {
                        match crate::chrome_cdp::launch_chrome_debug(
                            port,
                            &data_dir,
                            &custom_exe,
                            initial_url.as_deref(),
                        )
                        .await
                        {
                            Ok(st) => {
                                this.append_local_system_note(
                                    &conv,
                                    format!(
                                        "Connected to **Google Chrome Debug Mode** (`{}` on `127.0.0.1:{}` · {} tab{}). All `browser_*` tools now control Chrome directly via CDP without touching your mouse or keyboard.",
                                        st.browser_version,
                                        st.port,
                                        st.tabs.len(),
                                        if st.tabs.len() == 1 { "" } else { "s" },
                                    ),
                                );
                            }
                            Err(e) => {
                                this.append_local_system_note(
                                    &conv,
                                    format!("Chrome Debug Mode could not connect on port {port}: {e}"),
                                );
                            }
                        }
                    });
                    return;
                }
                "/context" => {
                    let candidates = self.build_candidates();
                    let active_label = candidates
                        .first()
                        .map(|c| format!("{} · {}", c.service.display_name, c.credentials.model_id))
                        .unwrap_or_else(|| "None configured".into());
                    let msgs = read_recover(&self.chat_messages).as_ref().clone();
                    let est_chars: usize = msgs.iter().map(|m| m.text().len()).sum();
                    let est_tokens = est_chars / 3;
                    let ws = self.harness.workspace_root();
                    let inst_names: Vec<String> =
                        gestu_tools::harness::discover_workspace_instructions(&ws)
                            .into_iter()
                            .map(|d| d.file_name)
                            .collect();
                    let tool_count = self.registry.builtin_ids().len();
                    let cp_count = lock_recover(&self.turn_checkpoints).len();
                    let sb_mode = self.settings.shell_sandbox_mode();
                    let lsp_names: Vec<String> = gestu_tools::lsp::detect_installed_servers()
                        .into_iter()
                        .filter(|v| v.get("installed").and_then(|b| b.as_bool()) == Some(true))
                        .filter_map(|v| {
                            v.get("server").and_then(|s| s.as_str()).map(str::to_string)
                        })
                        .collect();
                    let sub_list = gestu_tools::subagent::SubagentManager::global()
                        .list(&self.registry.context.data_dir);
                    let sub_count = sub_list.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
                    let report = format!(
                        "**Active Context Summary**\n\
                         - **Model:** `{active_label}`\n\
                         - **Conversation:** {} messages (~{} tokens)\n\
                         - **Workspace:** `{}`\n\
                         - **Loaded Instructions:** {}\n\
                         - **Built-in Tools:** {} active (incl. kernel sandbox, async subagents, LSP, WebView2 browser, git, Office/Adobe, UIA)\n\
                         - **Kernel Shell Sandbox:** `{sb_mode}` (change via `/sandbox` or Settings)\n\
                         - **LSP Servers Ready:** {}\n\
                         - **Subagents Recorded:** {} (inspect via `/agents`)\n\
                         - **Checkpoints available (`/rewind`):** {}",
                        msgs.len(),
                        est_tokens,
                        ws.display(),
                        if inst_names.is_empty() {
                            "none".to_string()
                        } else {
                            inst_names.join(", ")
                        },
                        tool_count,
                        if lsp_names.is_empty() {
                            "none (compiler fallback active)".to_string()
                        } else {
                            lsp_names.join(", ")
                        },
                        sub_count,
                        cp_count,
                    );
                    self.append_local_system_note(&conv_id, report);
                    return;
                }
                "/sandbox" => {
                    if rest.is_empty() {
                        let cur = self.settings.shell_sandbox_mode();
                        let eff = gestu_tools::win_sandbox::resolve_effective_sandbox_mode(
                            &cur,
                            self.is_full_access_effective(),
                            false,
                            None,
                        );
                        self.append_local_system_note(
                            &conv_id,
                            format!(
                                "**Kernel Shell Sandbox**\n\
                                 - **Configured:** `{cur}`\n\
                                 - **Effective:** `{}`\n\
                                 - Usage: `/sandbox auto | workspace-write | read-only | off`",
                                eff.id()
                            ),
                        );
                    } else {
                        self.settings.set_shell_sandbox_mode(rest);
                        let saved = self.settings.shell_sandbox_mode();
                        let _ = self.ui_tx.send(UiNotification::Refresh);
                        self.append_local_system_note(
                            &conv_id,
                            format!("Kernel shell sandbox mode updated to **`{saved}`**."),
                        );
                    }
                    return;
                }
                "/agents" => {
                    let list = gestu_tools::subagent::SubagentManager::global()
                        .list(&self.registry.context.data_dir);
                    let arr = list
                        .get("subagents")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let body = if arr.is_empty() {
                        "No active or persisted subagents yet. Ask the agent to use `subagent_spawn` for parallel background workers.".to_string()
                    } else {
                        let mut lines = vec![format!("**Subagents ({} recorded)**", arr.len())];
                        for a in arr.iter().take(12) {
                            let id = a.get("agent_id").and_then(|v| v.as_str()).unwrap_or("?");
                            let role = a.get("role").and_then(|v| v.as_str()).unwrap_or("Subagent");
                            let status = a.get("status").and_then(|v| v.as_str()).unwrap_or("?");
                            let mode = a.get("mode").and_then(|v| v.as_str()).unwrap_or("?");
                            let turns = a.get("turns").and_then(|v| v.as_u64()).unwrap_or(0);
                            lines.push(format!(
                                "- `{id}` · **{role}** (`{mode}`, `{status}`, {turns} turn(s))"
                            ));
                        }
                        lines.join("\n")
                    };
                    self.append_local_system_note(&conv_id, body);
                    return;
                }
                "/diff" => {
                    let ws = self.harness.workspace_root();
                    let body = match gestu_tools::git::top_level(&ws)
                        .and_then(|repo| gestu_tools::git::diff_text(&repo, None))
                    {
                        Ok(d) if d.trim().is_empty() => {
                            format!(
                                "Working tree in `{}` has no unstaged/tracked diff against HEAD.",
                                ws.display()
                            )
                        }
                        Ok(d) => {
                            let clipped: String = d.chars().take(12_000).collect();
                            format!("```diff\n{clipped}\n```")
                        }
                        Err(e) => format!("`/diff` error: {e}"),
                    };
                    self.append_local_system_note(&conv_id, body);
                    return;
                }
                "/todos" => {
                    let body = gestu_tools::shell_jobs::current_todo_state(&conv_id)
                        .map(|s| s.render_markdown())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| {
                            "No active task checklist for this conversation yet.".into()
                        });
                    self.append_local_system_note(&conv_id, body);
                    return;
                }
                "/rewind" => {
                    let msg = match self.rewind_last_checkpoint() {
                        Ok(ok) => ok,
                        Err(err) => format!("`/rewind`: {err}"),
                    };
                    self.append_local_system_note(&conv_id, msg);
                    return;
                }
                "/compact" => {
                    let mut guard = write_recover(&self.chat_messages);
                    let list = Arc::make_mut(&mut *guard);
                    if list.len() <= 6 {
                        drop(guard);
                        self.append_local_system_note(
                            &conv_id,
                            "Conversation is already compact (<= 6 messages).".into(),
                        );
                        return;
                    }
                    let before_chars: usize = list.iter().map(|m| m.text().len()).sum();
                    let split = list.len().saturating_sub(6);
                    let older: Vec<ChatMessage> = list.drain(..split).collect();
                    let mut bullets = Vec::new();
                    for m in older.iter().take(16) {
                        let role = match m.role {
                            ChatRole::User => "User",
                            ChatRole::Assistant => "Assistant",
                            ChatRole::Tool => "Tool",
                        };
                        let line: String = m.text().replace('\n', " ").chars().take(180).collect();
                        if !line.trim().is_empty() {
                            bullets.push(format!("- {role}: {line}"));
                        }
                    }
                    let digest = ChatMessage {
                        id: Uuid::new_v4().to_string(),
                        role: ChatRole::Assistant,
                        parts: vec![MessagePart::Text(format!(
                            "[Compacted {} earlier messages]\n{}",
                            older.len(),
                            bullets.join("\n")
                        ))],
                        attachments: Vec::new(),
                        ui_submission: None,
                        pending: false,
                        fallback_service_name: None,
                        status_note: true,
                        responses_id: None,
                        timestamp_epoch_ms: 0,
                        stat: None,
                        created_files: Vec::new(),
                    };
                    list.insert(0, digest);
                    let after_chars: usize = list.iter().map(|m| m.text().len()).sum();
                    let persisted_copy = list.clone();
                    drop(guard);
                    self.rewrite_persisted_messages(&conv_id, &persisted_copy);
                    write_recover(&self.session_system_prompts).remove(&conv_id);
                    self.append_local_system_note(
                        &conv_id,
                        format!(
                            "Compacted {} earlier messages (~{} → ~{} tokens).",
                            older.len(),
                            before_chars / 3,
                            after_chars / 3
                        ),
                    );
                    return;
                }
                "/review" => {
                    let ws = self.harness.workspace_root();
                    let diff_snippet = gestu_tools::git::top_level(&ws)
                        .and_then(|repo| gestu_tools::git::diff_text(&repo, None))
                        .unwrap_or_default();
                    let clipped: String = diff_snippet.chars().take(16_000).collect();
                    trimmed = if clipped.trim().is_empty() {
                        format!(
                            "Run a structured code review on the workspace `{}` using `git_status`, `git_log`, and `git_diff`. Focus on correctness bugs, concurrency/security issues, and missing tests. {}",
                            ws.display(),
                            rest
                        )
                    } else {
                        format!(
                            "Review these uncommitted changes in `{}` for correctness bugs, security boundaries, edge cases, and missing tests (cite exact files & lines). {}\n\n```diff\n{clipped}\n```",
                            ws.display(),
                            rest
                        )
                    };
                }
                "/init" => {
                    let ws = self.harness.workspace_root();
                    trimmed = format!(
                        "Inspect the workspace at `{}` (top-level files, build config, tests, conventions) and write a concise, practical `AGENTS.md` / `GESTU.md` documenting build commands, test commands, architecture, and key rules. {}",
                        ws.display(),
                        rest
                    );
                }
                _ => {}
            }
        }

        if let Some(issue) = self.chat_setup_issue() {
            if self.voice_mode() {
                self.end_voice_session();
            }
            let _ = self.ui_tx.send(UiNotification::StatusMessage(issue));
            return;
        }
        let attachments = std::mem::take(&mut *write_recover(&self.pending_attachments));
        if trimmed.is_empty() && attachments.is_empty() {
            return;
        }
        // Expand `@path/to/file` or `@path/to/file:10-80` mentions against the active workspace.
        let ws_root = self.harness.workspace_root();
        let expanded_text = expand_at_mentions_in_prompt(&trimmed, &ws_root);
        // Capture pre-turn git workspace checkpoint for `/rewind` off the UI thread so large
        // workspaces never stall frame rendering on Send.
        self.spawn_workspace_checkpoint(trimmed.clone());

        if turn_rt.begin() {
            if !expanded_text.is_empty() {
                turn_rt.steering_queue.enqueue(expanded_text);
                turn_rt
                    .pending_steering_count
                    .fetch_add(1, Ordering::SeqCst);
            }
            return;
        }

        let user_msg = ChatMessage {
            id: Uuid::new_v4().to_string(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text(expanded_text.clone())],
            attachments,
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: Utc::now().timestamp_millis(),
            stat: None,
            created_files: Vec::new(),
        };

        if from_composer {
            self.home.mark_user_turn(&user_msg.id);
        }
        let history_snapshot = {
            let mut guard = write_recover(&self.chat_messages);
            let list = Arc::make_mut(&mut *guard);
            list.push(user_msg.clone());
            list.clone()
        };

        let next_idx = (history_snapshot.len() - 1) as i64;
        let auto_rename_title = if history_snapshot.len() == 1 && !trimmed.is_empty() {
            Some(trimmed.chars().take(48).collect::<String>())
        } else {
            None
        };
        let user_persisted = user_msg.to_persisted();

        let evidence = (from_composer
            && user_msg.attachments.is_empty()
            && trimmed == raw_text.trim()
            && expanded_text == trimmed
            && !trimmed.starts_with('/'))
        .then_some(trimmed);
        self.spawn_turn_from_history_with_persist(
            conv_id,
            history_snapshot,
            None,
            None,
            evidence,
            Some((next_idx, user_persisted, auto_rename_title)),
        );
    }

    pub fn edit_and_resend_message(self: &Arc<Self>, msg_index: usize, new_text: String) {
        let trimmed = new_text.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let conv_id = crate::turn_runtime::read_recover(&self.current_conversation_id).clone();
        let turn_rt = self.runtime_for(&conv_id);
        if turn_rt.begin() {
            return;
        }

        let history_snapshot = {
            let mut guard = write_recover(&self.chat_messages);
            let list = Arc::make_mut(&mut *guard);
            if msg_index >= list.len() || list[msg_index].role != ChatRole::User {
                turn_rt.end();
                return;
            }
            let preserved_att = list[msg_index].attachments.clone();
            list.truncate(msg_index);
            let edited = ChatMessage {
                id: Uuid::new_v4().to_string(),
                role: ChatRole::User,
                parts: vec![MessagePart::Text(trimmed)],
                attachments: preserved_att,
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: Utc::now().timestamp_millis(),
                stat: None,
                created_files: Vec::new(),
            };
            list.push(edited);
            list.clone()
        };

        write_recover(&self.message_versions).truncate_from(&conv_id, msg_index);
        self.rewrite_persisted_messages(&conv_id, &history_snapshot);
        let evidence = history_snapshot
            .last()
            .filter(|m| m.attachments.is_empty() && m.ui_submission.is_none())
            .map(|m| m.text())
            .filter(|s| !s.starts_with('/'));
        self.spawn_turn_from_history(conv_id, history_snapshot, None, None, evidence);
    }

    pub fn regenerate_assistant_message(self: &Arc<Self>, msg_index: usize) {
        let conv_id = crate::turn_runtime::read_recover(&self.current_conversation_id).clone();
        let turn_rt = self.runtime_for(&conv_id);
        if turn_rt.begin() {
            return;
        }
        let (existing_msg, history_snapshot) = {
            let mut guard = write_recover(&self.chat_messages);
            let list = Arc::make_mut(&mut *guard);
            if msg_index >= list.len() || list[msg_index].role != ChatRole::Assistant {
                turn_rt.end();
                return;
            }
            let existing = list[msg_index].clone();
            list.truncate(msg_index);
            if list.is_empty() {
                list.push(existing);
                turn_rt.end();
                return;
            }
            (existing, list.clone())
        };

        {
            let mut vers = write_recover(&self.message_versions);
            vers.truncate_from(&conv_id, msg_index + 1);
            if !existing_msg.status_note {
                vers.record_existing(&conv_id, msg_index, existing_msg);
            }
        }
        self.rewrite_persisted_messages(&conv_id, &history_snapshot);
        self.spawn_turn_from_history(conv_id, history_snapshot, Some(msg_index), None, None);
    }

    pub fn retry_failed_message(self: &Arc<Self>, msg_index: usize) {
        let conv_id = crate::turn_runtime::read_recover(&self.current_conversation_id).clone();
        let turn_rt = self.runtime_for(&conv_id);
        if turn_rt.begin() {
            return;
        }
        let history_snapshot = {
            let mut guard = write_recover(&self.chat_messages);
            let list = Arc::make_mut(&mut *guard);
            if msg_index >= list.len() {
                turn_rt.end();
                return;
            }
            list.truncate(msg_index);
            if list.is_empty() {
                turn_rt.end();
                return;
            }
            list.clone()
        };
        self.rewrite_persisted_messages(&conv_id, &history_snapshot);
        self.spawn_turn_from_history(conv_id, history_snapshot, None, None, None);
    }

    pub fn switch_message_version(&self, msg_index: usize, delta: isize) {
        // Editing the visible (active) conversation's versions still
        // waits for ITS turn; other conversations' turns don't block it.
        if self.active_runtime().is_active() {
            return;
        }
        let conv_id = read_recover(&self.current_conversation_id).clone();
        let Some(chosen) = write_recover(&self.message_versions).switch(&conv_id, msg_index, delta)
        else {
            return;
        };
        {
            let mut guard = write_recover(&self.chat_messages);
            let list = Arc::make_mut(&mut *guard);
            if msg_index < list.len() {
                list[msg_index] = chosen.clone();
            } else {
                return;
            }
        }
        if let Err(e) =
            self.conversations_db
                .upsert_message(&conv_id, msg_index as i64, &chosen.to_persisted())
        {
            self.report_db_error("save switched message version", &e);
        }
        self.clear_compaction_checkpoint(&conv_id);
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn message_version_info(&self, msg_index: usize) -> Option<(usize, usize)> {
        let conv_id = read_recover(&self.current_conversation_id).clone();
        read_recover(&self.message_versions).info(&conv_id, msg_index)
    }

    pub fn branch_conversation_from(&self, msg_index: usize) -> Option<String> {
        let cur_id = read_recover(&self.current_conversation_id).clone();
        let source_title = read_recover(&self.saved_conversations)
            .iter()
            .find(|c| c.id == cur_id)
            .map(|c| c.title.clone())
            .unwrap_or_else(|| "Chat".into());
        let msgs = Arc::clone(&*read_recover(&self.chat_messages));
        let branched = build_branched_conversation(&source_title, &msgs, msg_index)?;
        let new_id = branched.id.clone();
        let branch_result = self.conversations_db.upsert_conversation(&branched);
        sync_pinned_notes_on_switch(
            &self.conversations_db,
            &self.pinned_notes,
            Some(&cur_id),
            &new_id,
        );
        if let Err(e) = branch_result {
            self.report_db_error("create branched conversation", &e);
        }
        self.settings.set_current_conversation_id(&new_id);
        *write_recover(&self.current_conversation_id) = new_id.clone();
        *write_recover(&self.chat_messages) = Arc::new(
            branched
                .messages
                .iter()
                .map(|m| m.to_chat_message())
                .collect(),
        );
        match self.conversations_db.list_conversations() {
            Ok(list) => {
                *write_recover(&self.saved_conversations) = Arc::new(list);
            }
            Err(e) => {
                self.report_db_error("reload conversation list after branch", &e);
            }
        }
        *write_recover(&self.active_route) = AppRoute::Chat;
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Some(new_id)
    }

    fn save_compaction_checkpoint(
        &self,
        conv_id: &str,
        checkpoint: gestu_llm::compaction::CompactionCheckpoint,
    ) {
        let snapshot = {
            let mut guard = write_recover(&self.compaction_checkpoints);
            guard.insert(conv_id.to_string(), checkpoint);
            guard.clone()
        };
        persist_compaction_checkpoints(&self.data_dir, &snapshot);
    }

    fn clear_compaction_checkpoint(&self, conv_id: &str) {
        let snapshot = {
            let mut guard = write_recover(&self.compaction_checkpoints);
            if guard.remove(conv_id).is_none() {
                return;
            }
            guard.clone()
        };
        persist_compaction_checkpoints(&self.data_dir, &snapshot);
    }

    fn rewrite_persisted_messages(&self, conv_id: &str, messages: &[ChatMessage]) {
        self.clear_compaction_checkpoint(conv_id);
        if let Ok(Some(mut conv)) = self.conversations_db.get_conversation(conv_id) {
            conv.messages = messages.iter().map(|m| m.to_persisted()).collect();
            conv.updated_at = Utc::now().timestamp_millis();
            if let Err(e) = self.conversations_db.upsert_conversation(&conv) {
                self.report_db_error("rewrite persisted messages", &e);
            }
        }
    }

    fn spawn_turn_from_history(
        self: &Arc<Self>,
        conv_id: String,
        history_snapshot: Vec<ChatMessage>,
        version_slot: Option<usize>,
        preferred_instance_id: Option<String>,
        commitment_evidence: Option<String>,
    ) {
        self.spawn_turn_from_history_with_persist(
            conv_id,
            history_snapshot,
            version_slot,
            preferred_instance_id,
            commitment_evidence,
            None,
        );
    }

    fn spawn_turn_from_history_with_persist(
        self: &Arc<Self>,
        conv_id: String,
        history_snapshot: Vec<ChatMessage>,
        version_slot: Option<usize>,
        preferred_instance_id: Option<String>,
        commitment_evidence: Option<String>,
        pending_user_persist: Option<(
            i64,
            gestu_storage::models::PersistedMessage,
            Option<String>,
        )>,
    ) {
        // S1b: stream buffers / status / start stamp / steering /
        // cancel all live on the ORIGINATING conversation's runtime.
        // `rt_ev` is captured by the event forwarder below; `turn_rt`
        // stays with the outer task for the engine call + teardown.
        let turn_rt = self.runtime_for(&conv_id);
        turn_rt.reset_for_turn();
        let report_session =
            if self.voice_mode() && *read_recover(&self.current_conversation_id) == conv_id {
                self.capture.report_session()
            } else {
                None
            };
        *write_recover(&self.last_telemetry) = None;
        let _ = self.ui_tx.send(UiNotification::Refresh);

        let (cancel_tx, cancel_rx) = watch::channel(false);
        turn_rt.set_cancel(cancel_tx);
        let rt_ev = Arc::clone(&turn_rt);
        // Length of the originating conversation's history at turn
        // start: base index for DB upserts when the origin is NOT the
        // active conversation (its messages are not in the visible
        // `chat_messages` list, so list length cannot supply the idx).
        let origin_base_len = history_snapshot.len();

        let this = self.clone();
        self.runtime.spawn(async move {
            // Persist the new user message off the UI thread before emitting assistant events,
            // guaranteeing strict SQLCipher write ordering without ever stalling the GPUI frame.
            if let Some((next_idx, persisted, auto_title)) = pending_user_persist {
                let db_ctrl = this.clone();
                let cid = conv_id.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if let Err(e) =
                        db_ctrl
                            .conversations_db
                            .upsert_message(&cid, next_idx, &persisted)
                    {
                        db_ctrl.report_db_error("save user message", &e);
                    }
                    if let Some(title) = auto_title {
                        if let Err(e) = db_ctrl.conversations_db.rename_conversation(&cid, &title) {
                            db_ctrl.report_db_error(
                                "auto-rename conversation from first message",
                                &e,
                            );
                        }
                        db_ctrl.refresh_saved_conversation(&cid);
                        let _ = db_ctrl.ui_tx.send(UiNotification::Refresh);
                    }
                })
                .await;
            }
            let mut candidates = this.build_candidates();
            // Phone PM chat pins its turn to the local instance when one is
            // configured; every other caller passes None and keeps the
            // active-instance-first order untouched.
            if let Some(preferred) = &preferred_instance_id {
                if let Some(pos) = candidates.iter().position(|c| c.instance_id == *preferred) {
                    let chosen = candidates.remove(pos);
                    candidates.insert(0, chosen);
                }
            }
            let first_user_text = history_snapshot
                .iter()
                .find(|m| m.role == ChatRole::User && !m.status_note)
                .map(|m| m.text());
            let last_user_text = history_snapshot
                .iter()
                .rev()
                .find(|m| m.role == ChatRole::User && !m.status_note)
                .map(|m| m.text());
            let direct = history_snapshot.last().filter(|m| m.role==ChatRole::User && !m.status_note && m.attachments.is_empty() && m.ui_submission.is_none())
                .and_then(|m| direct_turn::select(&m.text(), this.voice_mode()));
            let brief_turn = direct.is_some();
            if this.voice_mode() && let Some(req)=this.active_sherpa_request() {
                this.tts.prewarm(&req);
            }
            let sys_prompt = candidates.first().map(|c| {
                let mut prompt = this.resolve_pinned_system_prompt(&conv_id, c, first_user_text.as_deref());
                if !brief_turn && this.registry.is_tool_enabled("subagent_spawn")
                    && this.registry.is_tool_enabled("subagent_status") {
                    let auto = turn_rt.coordinate_agents.load(Ordering::Relaxed);
                    let workers = gestu_tools::subagent::SubagentManager::global().panel_rows(&conv_id);
                    prompt.push_str("\nMain Chat coordinates this conversation. Keep simple requests here. ");
                    prompt.push_str(if auto {
                        "For complex tasks delegate independent parts where useful, with distinct roles and scopes. "
                    } else {
                        "Delegate when the user asks for agents or parallel work. "
                    });
                    prompt.push_str("Use subagent_spawn with the least required access, default readonly. Reuse relevant workers. Collect results with subagent_status(wait_seconds=30), reconcile findings and report one answer including failures or pending work. Respect the user's constraints and approvals.\n");
                    // Only bounded identifiers and states from this conversation enter the prompt.
                    for row in workers.iter().take(12) {
                        let id = row["agent_id"].as_str().unwrap_or_default();
                        let status = row["status"].as_str().unwrap_or_default();
                        prompt.push_str(&format!("Worker {id} ({status})\n"));
                    }
                }
                prompt
            });
            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();

            let this_ev = this.clone();
            let conv_id_done = conv_id.clone();
            let is_local_turn = candidates
                .first()
                .is_some_and(|c| gestu_llm::catalog::is_local_endpoint(&c.service, &c.credentials));
            if read_recover(&this.is_speaking_msg_id).is_none() {
                write_recover(&this.voice_live_status).clear();
            }
            let fwd = tokio::spawn(async move {
                let mut throttler = StreamRefreshThrottler::new(STREAM_REFRESH_INTERVAL);
                let mut flush_timer: Option<std::pin::Pin<Box<tokio::time::Sleep>>> = None;
                let mut tool_refresh_tick = tokio::time::interval(Duration::from_secs(1));
                tool_refresh_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut pending_created_files: Vec<CreatedFile> = Vec::new();
                let mut last_assistant_entry: Option<(usize, ChatMessage)> = None;
                // Count of messages this turn has appended to its
                // ORIGIN conversation (see `origin_base_len`).
                let mut turn_appended: usize = 0;

                loop {
                    tokio::select! {
                        biased;
                        maybe_ev = ev_rx.recv() => {
                            let Some(first_ev) = maybe_ev else {
                                if throttler.take_pending(Instant::now()) {
                                    let _ = this_ev.ui_tx.send(UiNotification::Refresh);
                                }
                                break;
                            };

                            let mut immediate_refresh = false;
                            let mut had_delta = false;
                            let mut coalesced_text = String::new();
                            let mut coalesced_reasoning = String::new();
                            let mut next_ev = Some(first_ev);

                            while let Some(ev) = next_ev {
                                match ev {
                                    TurnEvent::Status(s) => {
                                        rt_ev.set_status(s);
                                        immediate_refresh = true;
                                    }
                                    TurnEvent::TextDelta(t) => {
                                        coalesced_text.push_str(&t);
                                        had_delta = true;
                                    }
                                    TurnEvent::ReasoningDelta(r) => {
                                        coalesced_reasoning.push_str(&r);
                                        had_delta = true;
                                    }
                                    TurnEvent::ToolCallStarted {
                                        id,
                                        name,
                                        arguments,
                                    } => {
                                        if !coalesced_text.is_empty() {
                                            rt_ev.append_text(&coalesced_text);
                                            coalesced_text.clear();
                                        }
                                        if !coalesced_reasoning.is_empty() {
                                            rt_ev.append_reasoning(&coalesced_reasoning);
                                            coalesced_reasoning.clear();
                                        }
                                        rt_ev.start_tool(id, name.clone(), &arguments);
                                        let running_count = rt_ev.active_tools_snapshot().len();
                                        let status_text = if running_count > 1 {
                                            format!("Running {running_count} tools ({name})...")
                                        } else if name == "execute_shell_command" {
                                            "Running shell command...".to_string()
                                        } else {
                                            format!("Running {name}...")
                                        };
                                        rt_ev.set_status(status_text);
                                        immediate_refresh = true;
                                    }
                                    TurnEvent::ToolCallFinished {
                                        id,
                                        name,
                                        content,
                                        succeeded,
                                        ..
                                    } => {
                                        rt_ev.finish_tool(&id, &name);
                                        let remaining = rt_ev.active_tools_snapshot();
                                        if let Some(first) = remaining.first() {
                                            let status_text = if remaining.len() > 1 {
                                                format!(
                                                    "Running {} tools ({})...",
                                                    remaining.len(),
                                                    first.name
                                                )
                                            } else if first.name == "execute_shell_command" {
                                                "Running shell command...".to_string()
                                            } else {
                                                format!("Running {}...", first.name)
                                            };
                                            rt_ev.set_status(status_text);
                                        } else {
                                            rt_ev.set_status("Analyzing tool output...");
                                        }
                                        if succeeded {
                                            crate::ui::file_paths::invalidate_path_cache();
                                            if name == "set_pinned_notes" {
                                                persist_pinned_notes(
                                                    &this_ev.conversations_db,
                                                    &conv_id,
                                                    &this_ev.pinned_notes,
                                                );
                                            }
                                            if matches!(name.as_str(), "skill_create" | "skill_delete")
                                            {
                                                this_ev.harness.reload_workspace_metadata();
                                            }
                                            if let Some(cf) =
                                                extract_created_file_from_tool_output(&content)
                                            {
                                                pending_created_files.push(cf);
                                            }
                                            if name == "apply_patch" && content.starts_with("Applied patch:") {
                                                let root = &this_ev.registry.context.workspace_dir;
                                                for rel in content.lines().filter_map(|l|l.strip_prefix("Added: ")) {
                                                    let path = root.join(rel);
                                                    if let Ok(meta) = path.metadata() && meta.is_file() {
                                                        pending_created_files.push(CreatedFile {
                                                            path: path.display().to_string(),
                                                            size_bytes: meta.len() as i64,
                                                        });
                                                    }
                                                }
                                            }
                                        }
                                        immediate_refresh = true;
                                    }
                                    TurnEvent::Telemetry {
                                        input_tokens,
                                        output_tokens,
                                        cache_hit_tokens,
                                        tok_per_sec,
                                        elapsed_ms,
                                        estimated_cost_usd,
                                    } => {
                                        *write_recover(&this_ev.last_telemetry) =
                                            Some(TelemetrySnapshot {
                                                input_tokens,
                                                output_tokens,
                                                cache_hit_tokens,
                                                tok_per_sec,
                                                elapsed_ms,
                                                estimated_cost_usd,
                                            });
                                        immediate_refresh = true;
                                    }
                                    TurnEvent::Compacted(cp) => {
                                        this_ev.save_compaction_checkpoint(&conv_id, *cp);
                                    }
                                    TurnEvent::MessageAppended(mut msg) => {
                                        rt_ev.note_public_message(&msg);
                                        coalesced_text.clear();
                                        coalesced_reasoning.clear();
                                        rt_ev.clear_stream_deltas();
                                        if msg.role == ChatRole::Assistant
                                            && !pending_created_files.is_empty()
                                        {
                                            msg.created_files.append(&mut pending_created_files);
                                        }
                                        let is_final_assistant = msg.role == ChatRole::Assistant
                                            && !msg.status_note
                                            && msg.tool_calls().is_empty();
                                        if is_final_assistant {
                                            let body = msg.text();
                                            for ui_block in
                                                extract_fenced_blocks_detailed(&body, "gestu-ui")
                                            {
                                                if let Some(issue) =
                                                    diagnose_gestu_ui_block(&ui_block)
                                                {
                                                    this_ev.record_ui_issue_for(&conv_id, issue);
                                                }
                                            }
                                            for widget_block in extract_fenced_blocks_detailed(
                                                &body,
                                                "gestu-widget",
                                            ) {
                                                if !widget_block.closed {
                                                    this_ev.record_widget_report_for(
                                                        &conv_id,
                                                        "- A `gestu-widget` block was truncated before its closing fence (unclosed code fence). Keep widgets compact so the full document completes.",
                                                    );
                                                }
                                                if widget_block.auto_detected {
                                                    let used = if widget_block.lang.is_empty() {
                                                        "plain code fence".to_string()
                                                    } else {
                                                        format!("```{}", widget_block.lang)
                                                    };
                                                    this_ev.record_widget_report_for(
                                                        &conv_id,
                                                        format!(
                                                            "- Used {used} instead of ```gestu-widget for a live widget. Always use ```gestu-widget."
                                                        ),
                                                    );
                                                }
                                                let unwrapped_widget =
                                                    strip_wrapping_fence(&widget_block.content)
                                                        .trim();
                                                if crate::widget_spec::is_spec(unwrapped_widget)
                                                    && let Err(err) =
                                                        crate::widget_spec::expand(unwrapped_widget)
                                                {
                                                    this_ev.record_widget_report_for(
                                                        &conv_id,
                                                        format!("- JSON widget spec error: {err}"),
                                                    );
                                                }
                                                let sanitized = crate::live_widget::sanitize(
                                                    &widget_block.content,
                                                );
                                                if let Some(report) =
                                                    crate::live_widget::format_findings_report(
                                                        &sanitized.findings,
                                                    )
                                                {
                                                    this_ev
                                                        .record_widget_report_for(&conv_id, report);
                                                }
                                            }
                                        }
                                        // S1b residual coupling: `chat_messages`
                                        // is the ACTIVE conversation's visible
                                        // list only. When this turn's origin is
                                        // active, append exactly as before.
                                        // When it is not (user switched away
                                        // mid-turn), the message still persists
                                        // to the ORIGIN conversation below at
                                        // its origin-scoped idx, but the visible
                                        // list is left untouched — S3 UI will own
                                        // per-conversation views. Auto-speak is
                                        // likewise gated on origin == active.
                                        let origin_is_active = *crate::turn_runtime::read_recover(
                                            &this_ev.current_conversation_id,
                                        ) == conv_id;
                                        let speak_payload = if origin_is_active && this_ev.capture.can_report(report_session) {
                                            crate::voice::should_auto_speak_message(
                                                &msg,
                                                this_ev.settings.read_replies_aloud(),
                                                this_ev.voice_mode(),
                                            )
                                            .map(|_| (msg.id.clone(), msg.text()))
                                        } else {
                                            None
                                        };
                                        let idx = if origin_is_active {
                                            let mut guard = crate::turn_runtime::write_recover(
                                                &this_ev.chat_messages,
                                            );
                                            let list = Arc::make_mut(&mut *guard);
                                            let idx = list.len();
                                            list.push((*msg).clone());
                                            idx
                                        } else {
                                            origin_base_len + turn_appended
                                        };
                                        turn_appended += 1;
                                        if msg.role == ChatRole::Assistant && !msg.status_note {
                                            last_assistant_entry = Some((idx, (*msg).clone()));
                                        }
                                        if let Some(slot_idx) = version_slot
                                            && idx == slot_idx
                                            && msg.role == ChatRole::Assistant
                                        {
                                            write_recover(&this_ev
                                                .message_versions
                                                )
                                                .push_new_version(
                                                    &conv_id,
                                                    slot_idx,
                                                    (*msg).clone(),
                                                );
                                        }
                                        if let Err(e) = this_ev.conversations_db.upsert_message(
                                            &conv_id,
                                            idx as i64,
                                            &msg.to_persisted(),
                                        ) {
                                            this_ev.report_db_error("save streamed message", &e);
                                        }
                                        if let Some((mid, mtxt)) = speak_payload {
                                            if this_ev.voice_mode()
                                                && report_session.is_some()
                                                && this_ev.capture.can_report(report_session)
                                            {
                                                this_ev.capture.waiting.store(false, Ordering::SeqCst);
                                            }
                                            this_ev.speak_message(mid, mtxt);
                                        }
                                        immediate_refresh = true;
                                    }
                                    TurnEvent::Completed {
                                        used_service_id,
                                        used_model_id,
                                        stats,
                                        ..
                                    } => {
                                        let stat = response_stat_from_turn(
                                            &used_service_id,
                                            &used_model_id,
                                            &stats,
                                            Utc::now().timestamp_millis(),
                                        );
                                        this_ev.settings.append_response_stat(stat.clone());
                                        if let Some((idx, mut msg)) = last_assistant_entry.take() {
                                            msg.stat = Some(stat.clone());
                                            if let Err(e) =
                                                this_ev.conversations_db.upsert_message(
                                                    &conv_id,
                                                    idx as i64,
                                                    &msg.to_persisted(),
                                                )
                                            {
                                                this_ev
                                                    .report_db_error("save message stats", &e);
                                            }
                                            if *read_recover(&this_ev.current_conversation_id)
                                                == conv_id
                                            {
                                                let mut guard =
                                                    write_recover(&this_ev.chat_messages);
                                                let list = Arc::make_mut(&mut *guard);
                                                if idx < list.len() && list[idx].id == msg.id {
                                                    list[idx].stat = Some(stat);
                                                }
                                            }
                                        }
                                        persist_pinned_notes(
                                            &this_ev.conversations_db,
                                            &conv_id,
                                            &this_ev.pinned_notes,
                                        );
                                        immediate_refresh = true;
                                    }
                                    TurnEvent::Failed(err_msg) => {
                                        let err_note = ChatMessage {
                                            id: Uuid::new_v4().to_string(),
                                            role: ChatRole::Assistant,
                                            parts: vec![MessagePart::Text(format!(
                                                "Error: {err_msg}"
                                            ))],
                                            attachments: Vec::new(),
                                            ui_submission: None,
                                            pending: false,
                                            fallback_service_name: None,
                                            status_note: true,
                                            responses_id: None,
                                            timestamp_epoch_ms: Utc::now().timestamp_millis(),
                                            stat: None,
                                            created_files: Vec::new(),
                                        };
                                        // Same S1b gating as MessageAppended:
                                        // visible-list append only when the
                                        // origin conversation is active; the
                                        // error note always persists to the
                                        // origin at its origin-scoped idx.
                                        let origin_is_active = *crate::turn_runtime::read_recover(
                                            &this_ev.current_conversation_id,
                                        ) == conv_id;
                                        let idx = if origin_is_active {
                                            let mut guard = crate::turn_runtime::write_recover(
                                                &this_ev.chat_messages,
                                            );
                                            let list = Arc::make_mut(&mut *guard);
                                            let idx = list.len() as i64;
                                            list.push(err_note.clone());
                                            idx
                                        } else {
                                            (origin_base_len + turn_appended) as i64
                                        };
                                        turn_appended += 1;
                                        if let Err(e) = this_ev.conversations_db.upsert_message(
                                            &conv_id,
                                            idx,
                                            &err_note.to_persisted(),
                                        ) {
                                            this_ev.report_db_error("save error note", &e);
                                        }
                                        immediate_refresh = true;
                                    }
                                }
                                next_ev = ev_rx.try_recv().ok();
                            }

                            if !coalesced_text.is_empty() {
                                rt_ev.append_text(&coalesced_text);
                            }
                            if !coalesced_reasoning.is_empty() {
                                rt_ev.append_reasoning(&coalesced_reasoning);
                            }

                            let is_visible_conv =
                                *read_recover(&this_ev.current_conversation_id) == conv_id;
                            let now = Instant::now();
                            // Adapt UI refresh cadence as streaming text grows so 3,000-word essays
                            // stay smooth without pegging the UI thread or GPU against local inference.
                            let active_len = rt_ev.stream_deltas_len();
                            let adaptive_interval = if active_len >= 12_000 {
                                Duration::from_millis(100)
                            } else if active_len >= 4_000 {
                                Duration::from_millis(60)
                            } else {
                                STREAM_REFRESH_INTERVAL
                            };
                            throttler.set_interval(adaptive_interval);
                            if immediate_refresh {
                                throttler.mark_sent(now);
                                flush_timer = None;
                                if is_visible_conv {
                                    let _ = this_ev.ui_tx.send(UiNotification::Refresh);
                                }
                            } else if had_delta && is_visible_conv {
                                if throttler.on_delta(now) {
                                    flush_timer = None;
                                    let _ = this_ev.ui_tx.send(UiNotification::Refresh);
                                } else if flush_timer.is_none()
                                    && let Some(delay) = throttler.next_flush_delay(now)
                                {
                                    flush_timer = Some(Box::pin(tokio::time::sleep(delay)));
                                }
                            }
                        }
                        _ = tool_refresh_tick.tick() => {
                            let origin_is_active = *read_recover(&this_ev.current_conversation_id) == conv_id;
                            // A busy tool can be quiet for minutes. Refresh elapsed time
                            // and local counters.
                            if origin_is_active && rt_ev.has_active_tools() {
                                let _ = this_ev.ui_tx.send(UiNotification::Refresh);
                            }
                        }
                        _ = async {
                            if let Some(timer) = flush_timer.as_mut() {
                                timer.await;
                            } else {
                                std::future::pending::<()>().await;
                            }
                        } => {
                            flush_timer = None;
                            if throttler.take_pending(Instant::now()) {
                                let _ = this_ev.ui_tx.send(UiNotification::Refresh);
                            }
                        }
                    }
                }
            });

            let local_ctx = {
                let live = this.local_llama.status_snapshot().context_window_tokens;
                if live > 0 {
                    Some(live)
                } else {
                    Some(this.local_llama.config().context_tokens)
                }
            };
            let active_ctx = candidates.first().map(|c| {
                gestu_llm::compaction::PromptBudgetArbitrator::resolve_context_window(
                    &c.service,
                    &c.credentials,
                    local_ctx,
                )
            });
            let mut request_history_seed = if let Some(ctx_win) = active_ctx {
                let maybe_cp = read_recover(&this.compaction_checkpoints)
                    .get(&conv_id_done)
                    .cloned();
                match maybe_cp {
                    Some(cp) if cp.ctx_window == ctx_win && cp.is_local == is_local_turn => {
                        if let Some(sliced) = cp.apply(&history_snapshot) {
                            tracing::info!(
                                conv_id = %conv_id_done,
                                full_msgs = history_snapshot.len(),
                                active_msgs = sliced.len(),
                                ctx_window = ctx_win,
                                "applied persisted compaction checkpoint"
                            );
                            if !this.settings.total_privacy_mode()
                                && this.settings.live_wire_tap_enabled()
                            {
                                gestu_llm::trace_log::append_trace_event(
                                    &this.data_dir.join("logs"),
                                    serde_json::json!({
                                        "event": "checkpoint_applied",
                                        "agent": if is_local_turn { "main/local" } else { "main" },
                                        "conv_id": conv_id_done,
                                        "full_msgs": history_snapshot.len(),
                                        "active_msgs": sliced.len(),
                                        "ctx_window": ctx_win,
                                        "first_kept_msg_id": cp.first_kept_msg_id,
                                        "has_summary": cp.summary_message.is_some(),
                                    }),
                                );
                            }
                            sliced
                        } else {
                            this.clear_compaction_checkpoint(&conv_id_done);
                            history_snapshot
                        }
                    }
                    _ => history_snapshot,
                }
            } else {
                history_snapshot
            };

            // Attach one-shot UI/widget error feedback (scoped strictly to this conversation) and
            // newly triggered skills to the trailing user message in the transient request seed
            // rather than mutating the pinned system prompt, preserving KV prefix cache across the
            // entire prior conversation.
            let voice_only_turn = this.voice_mode()
                && *read_recover(&this.current_conversation_id) == conv_id_done;
            if let Some(ref pinned_sp) = sys_prompt
                && let Some(tail_note) = this.take_ephemeral_turn_tail_notes(
                    &conv_id_done,
                    !voice_only_turn,
                    last_user_text.as_deref(),
                    is_local_turn,
                    pinned_sp,
                )
            {
                append_tail_note_to_last_user(&mut request_history_seed, &tail_note);
            }

            let turn_ctx = tool_context_for_root(
                this.registry.context.as_ref(),
                this.registry.context.workspace_dir.clone(),
                Some(conv_id_done.clone()),
            );
            let turn_hooks = gestu_tools::hooks::WorkspaceTurnHooks::new(
                turn_ctx.workspace_dir.clone(),
                this.data_dir.clone(),
                true,
                this.settings.total_privacy_mode(),
            );
            let is_heartbeat_chat = this
                .conversations_db
                .get_conversation(&conv_id_done)
                .ok()
                .flatten()
                .is_some_and(|c| c.r#type == "heartbeat");
            let turn_opts = TurnOptions {
                total_privacy: Some(this.settings.total_privacy_mode()),
                dry_run: Some(this.settings.dry_run_mode()),
                direct,
                // S1b: this turn drains ITS conversation's steering queue.
                steering_queue: Some(turn_rt.steering_queue.as_ref()),
                hooks: Some(&turn_hooks),
                compaction_mode: this.settings.compaction_mode(),
                is_heartbeat_chat,
                wire_tap_agent: Some(if is_local_turn {
                    "main/local".to_string()
                } else {
                    "main".to_string()
                }),
                ..Default::default()
            };

            let turn_registry = this.registry.with_context_keeping_shared_folders(turn_ctx);

            let turn = this.engine.run_turn_with_options(
                    TurnParams {
                        candidates,
                        history: request_history_seed,
                        system_prompt: sys_prompt,
                        request_timeout: Some(Duration::from_secs(180)),
                        allow_tools: true,
                    },
                    Some(&turn_registry),
                    Some(&ev_tx),
                    Some(&cancel_rx),
                    turn_opts,
                );
            let turn_res = gestu_tools::turn::with_user_text(commitment_evidence, turn).await;

            if let Err(LlmError::QuotaExceeded {
                is_free_tier,
                resets_at,
                message,
                ..
            }) = turn_res
            {
                *write_recover(&this.quota_lockout) = Some(QuotaLockoutInfo {
                    is_free_tier,
                    resets_at,
                    message,
                });
            }

            drop(ev_tx);
            let _ = fwd.await;
            // Release only THIS turn's runtime slot (concurrent turns on
            // other conversations keep streaming).
            turn_rt.finish_turn();
            if read_recover(&this.is_speaking_msg_id).is_none() {
                write_recover(&this.voice_live_status).clear();
            }
            this.refresh_saved_conversation(&conv_id_done);
            let _ = this.ui_tx.send(UiNotification::Refresh);
            // A turn that ended with nothing to read aloud still hands the floor back.
            this.resume_voice_listening();
        });
    }

    pub(crate) fn build_candidates(&self) -> Vec<ProviderCandidate> {
        let total_privacy = self.settings.total_privacy_mode();
        let exp_sub_enabled =
            gestu_llm::subscription_auth::experimental_subscription_auth_enabled(&self.settings);
        let mut ordered = self.ready_instances();
        let has_local = self
            .settings
            .configured_service_instances()
            .iter()
            .any(|i| service_by_id(&i.service_id).is_on_device);
        let local_selected = self.selected_local_model();

        if total_privacy
            && !has_local
            && !local_selected.is_empty()
            && self.settings.service_instance_enabled("litert")
        {
            ordered.insert(
                0,
                ServiceInstance {
                    instance_id: "litert".to_string(),
                    service_id: "litert".to_string(),
                },
            );
        }

        ordered
            .into_iter()
            .filter(|i| {
                i.instance_id != gestu_llm::pro::PAID_MANAGED_INSTANCE_ID
                    || self.pro_manager.managed_base_url_for_instance(i).is_some()
            })
            .filter_map(|inst| {
                let svc = service_by_id(&inst.service_id);
                let snapshot = self.settings.instance_snapshot(&inst.instance_id);
                if !snapshot.enabled()
                    || (!snapshot.matches_instance(&inst, false)
                        && !(total_privacy && !has_local && inst.instance_id == "litert"))
                {
                    return None;
                }
                Some((inst, svc, snapshot))
            })
            .map(|(inst, svc, snapshot)| {
                let raw_base = snapshot.base_url().to_owned();
                if self.free_cloud.is_managed_instance(&inst.instance_id) {
                    return ProviderCandidate {
                        instance_id: inst.instance_id,
                        service: service_by_id("openai-compatible"),
                        credentials: ServiceCredentials {
                            api_key: String::new(),
                            model_id: self.free_cloud.model_alias().into(),
                            base_url: self.free_cloud.base_url(),
                            thinking_effort: String::new(),
                            is_managed_route: false,
                            is_free_managed_route: true,
                        },
                        fallback_display_name: Some("Gestu Cloud (Free)".into()),
                    };
                }

                if svc.protocol == gestu_llm::catalog::ApiProtocol::CliAgent {
                    // Local CLI agent: the instance Base URL setting carries the
                    // command template (e.g. `claude -p {prompt}`); the adapter
                    // runs it as a subprocess per turn. No API key, no managed route.
                    let m = snapshot.effective_model_id().to_owned();
                    let model_id = if m.is_empty() {
                        svc.default_model.unwrap_or("cli").to_string()
                    } else {
                        m
                    };
                    let fallback_label =
                        gestu_llm::subscription_auth::subscription_instance_display_name(
                            &inst.instance_id,
                        )
                        .unwrap_or("Local CLI agent")
                        .to_string();
                    return ProviderCandidate {
                        instance_id: inst.instance_id.clone(),
                        service: svc,
                        credentials: ServiceCredentials {
                            api_key: String::new(),
                            model_id,
                            base_url: raw_base,
                            thinking_effort: String::new(),
                            is_managed_route: false,
                            is_free_managed_route: false,
                        },
                        fallback_display_name: Some(fallback_label),
                    };
                }

                if svc.is_on_device {
                    // The global selection wins over the instance's own model id: an older build
                    // stored `custom-<stem>` ids there that no longer resolve once a file lives in
                    // a model folder rather than the imports folder.
                    let m = snapshot.effective_model_id().to_owned();
                    let model_id = if !local_selected.is_empty() {
                        local_selected.clone()
                    } else {
                        m
                    };
                    let local_label = match LocalModelFormat::detect_from_path(Path::new(&model_id))
                    {
                        Some(LocalModelFormat::Basalt) => "Local Basalt",
                        Some(LocalModelFormat::SafeTensors) => "Local SafeTensors",
                        _ => "Local GGUF",
                    };
                    return ProviderCandidate {
                        instance_id: inst.instance_id.clone(),
                        service: svc,
                        credentials: ServiceCredentials {
                            api_key: String::new(),
                            model_id,
                            base_url: raw_base,
                            thinking_effort: snapshot.thinking_mode().to_owned(),
                            is_managed_route: false,
                            is_free_managed_route: false,
                        },
                        fallback_display_name: Some(local_label.to_string()),
                    };
                }

                if inst.instance_id == gestu_llm::subscription_auth::OPENAI_SIWC_INSTANCE_ID {
                    let api_key = if exp_sub_enabled && !total_privacy {
                        gestu_llm::subscription_auth::load_openai_siwc_session(&self.settings)
                            .map(|s| s.access_token)
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let m = snapshot.effective_model_id().to_owned();
                    let model_id = if m.is_empty() {
                        gestu_llm::subscription_auth::OPENAI_SIWC_DEFAULT_MODEL.to_string()
                    } else {
                        m
                    };
                    return ProviderCandidate {
                        instance_id: inst.instance_id.clone(),
                        service: svc,
                        credentials: ServiceCredentials {
                            api_key,
                            model_id,
                            base_url: raw_base,
                            thinking_effort: snapshot.thinking_mode().to_owned(),
                            is_managed_route: false,
                            is_free_managed_route: false,
                        },
                        fallback_display_name: Some(
                            "ChatGPT Subscription (Experimental)".to_string(),
                        ),
                    };
                }

                let managed_url = self
                    .pro_manager
                    .managed_base_url_for_snapshot(&inst, &snapshot);
                let api_key = if managed_url.is_some() {
                    self.pro_manager.virtual_key()
                } else {
                    snapshot.api_key().to_owned()
                };
                let model_id = self
                    .pro_manager
                    .managed_prompt_alias_for_snapshot(&inst, &snapshot)
                    .unwrap_or_else(|| {
                        let m = snapshot.effective_model_id().to_owned();
                        if m.is_empty() {
                            svc.default_model.unwrap_or("").to_string()
                        } else {
                            m
                        }
                    });
                let base_url = managed_url.clone().unwrap_or(raw_base);
                let raw_thinking = snapshot.thinking_mode().to_owned();
                let thinking_effort = if managed_url.is_some()
                    && model_id == gestu_llm::pro::ULTRA_MANAGED_MODEL_ALIAS
                    && raw_thinking.trim().is_empty()
                {
                    "high".to_string()
                } else {
                    raw_thinking
                };
                let fallback_name = self.pro_manager.display_name_for_instance(&inst);
                ProviderCandidate {
                    instance_id: inst.instance_id.clone(),
                    service: svc,
                    credentials: ServiceCredentials {
                        api_key,
                        model_id,
                        base_url,
                        thinking_effort,
                        is_managed_route: managed_url.is_some(),
                        is_free_managed_route: false,
                    },
                    fallback_display_name: Some(fallback_name),
                }
            })
            .collect()
    }

    fn resolve_pinned_system_prompt(
        &self,
        conv_id: &str,
        active: &ProviderCandidate,
        first_user_prompt: Option<&str>,
    ) -> String {
        use std::hash::{Hash, Hasher};

        let is_local = gestu_llm::catalog::is_local_endpoint(&active.service, &active.credentials);
        let voice_mode =
            self.voice_mode() && *read_recover(&self.current_conversation_id) == conv_id;
        let (dynamic_ui, vector_art) =
            chat_ui_flags(true, voice_mode, self.settings.vector_art_enabled());
        let (_, loaded) = self.registry.catalog_sections_for(is_local);
        let active_ws = self.harness.workspace_root();
        let workspace_path = active_ws.is_dir().then_some(active_ws);

        let mut soul_hasher = std::collections::hash_map::DefaultHasher::new();
        self.settings.soul_text().hash(&mut soul_hasher);
        self.settings.memory_instructions().hash(&mut soul_hasher);

        let mut folder_hasher = std::collections::hash_map::DefaultHasher::new();
        for f in self.settings.shared_folders() {
            f.path.hash(&mut folder_hasher);
        }

        let mut email_hasher = std::collections::hash_map::DefaultHasher::new();
        for a in self.email_store.list() {
            if !a.email.trim().is_empty() {
                a.email.hash(&mut email_hasher);
            }
        }

        let pin_key = SystemPromptPinKey {
            service_id: active.service.id.to_string(),
            model_id: active.credentials.model_id.clone(),
            is_local,
            voice_mode,
            dynamic_ui,
            vector_art,
            memory_enabled: self.settings.is_memory_enabled(),
            memory_writes_enabled: self.settings.is_memory_writes_enabled(),
            scheduling_enabled: self.settings.is_scheduling_enabled(),
            soul_hash: soul_hasher.finish(),
            shared_folders_hash: folder_hasher.finish(),
            email_accounts_hash: email_hasher.finish(),
            workspace_path,
            loaded_tools_section: loaded,
        };

        if let Some(existing) = read_recover(&self.session_system_prompts).get(conv_id)
            && existing.key == pin_key
        {
            return existing.prompt.clone();
        }

        let built = self.build_system_prompt_with_context_inner(
            active,
            true,
            voice_mode,
            Some(conv_id),
            None,
            first_user_prompt,
            false,
        );
        write_recover(&self.session_system_prompts).insert(
            conv_id.to_string(),
            PinnedSystemPrompt {
                key: pin_key,
                prompt: built.clone(),
            },
        );
        built
    }

    fn take_ephemeral_turn_tail_notes(
        &self,
        conv_id: &str,
        include_ui_feedback: bool,
        last_user_prompt: Option<&str>,
        is_local: bool,
        pinned_sys_prompt: &str,
    ) -> Option<String> {
        let mut sections: Vec<String> = Vec::new();
        if include_ui_feedback {
            if let Some(issues) = write_recover(&self.last_ui_issues).take(conv_id)
                && !issues.trim().is_empty()
            {
                sections.push(format!(
                    "## UI Issues In Your Last Layout\n\
Parts of the gestu-ui you produced did not render as intended:\n\
{}\n\
Fix these in your next layout, and do not repeat them.",
                    issues.trim()
                ));
            }
            if let Some(report) = write_recover(&self.last_widget_report).take(conv_id)
                && !report.trim().is_empty()
            {
                sections.push(format!(
                    "## Live Widget Report For Your Last Answer\n\
Your last live widget did not run as you wrote it:\n\
{}\n\
Fix these in your next widget, and do not repeat them.",
                    report.trim()
                ));
            }
        }
        if let Some(prompt) = last_user_prompt.map(str::trim).filter(|s| !s.is_empty()) {
            let active_ws = self.harness.workspace_root();
            let ws_opt = active_ws.is_dir().then_some(active_ws.clone());
            let ws_skills = SkillManager::new(self.settings.clone(), self.data_dir.clone(), ws_opt);
            let max_auto = if is_local { 1 } else { 2 };
            let max_body = if is_local { 1_500 } else { 2_200 };
            for skill in ws_skills.match_triggers(prompt).into_iter().take(max_auto) {
                let header = format!("### Auto-Activated Skill: `{}`", skill.id);
                if !pinned_sys_prompt.contains(&header) {
                    let body: String = skill.body.chars().take(max_body).collect();
                    sections.push(format!("{header}\n{}", body.trim()));
                }
            }
            if self.settings.is_memory_enabled() {
                let ranked = self
                    .memory_store
                    .search_ranked(prompt, true, true, false, None, 8);
                let candidates: Vec<gestu_storage::models::MemoryEntry> = ranked
                    .memories
                    .into_iter()
                    .map(|h| h.entry)
                    .chain(ranked.evicted_matches.into_iter().map(|h| h.entry))
                    .collect();
                if !candidates.is_empty()
                    && let Some(block) = gestu_llm::prompt::format_turn_recalled_memories(
                        &candidates,
                        Some(prompt),
                        active_ws.to_str(),
                        4,
                    )
                {
                    sections.push(block);
                }
            }
        }
        if let Some(browser_note) = crate::browser_pane::format_browser_state_for_model() {
            sections.push(browser_note);
        }
        if let Some(desktop_note) = self.format_desktop_state_for_model() {
            sections.push(desktop_note);
        }
        if sections.is_empty() {
            None
        } else {
            Some(sections.join("\n\n"))
        }
    }

    fn has_desktop_tools_enabled(&self) -> bool {
        [
            "desktop_observe",
            "desktop_act",
            "desktop_list_apps",
            "desktop_list_windows",
            "desktop_window",
            "desktop_launch_app",
            "desktop_screenshot",
            "desktop_ui_tree",
            "desktop_ui_action",
            "desktop_click",
            "desktop_active_window",
        ]
        .iter()
        .any(|id| self.registry.is_tool_enabled(id))
    }

    /// Returns a compact, fast (~<1ms) `[Desktop State]` footer for transient user-turn
    /// injection (never appended to the system prompt, keeping KV prefix caches intact).
    /// Also drains any one-shot external-activity notice from `gestu_tools::input_watch`.
    fn format_desktop_state_for_model(&self) -> Option<String> {
        if !self.has_desktop_tools_enabled() {
            return None;
        }
        let (title, process) = foreground_window_summary();
        Some(gestu_tools::desktop_control::format_desktop_state_footer(
            &title,
            &process,
            current_process_is_elevated(),
        ))
    }

    fn build_system_prompt_with_context(
        &self,
        active: &ProviderCandidate,
        chat_ui: bool,
        workspace_override: Option<&Path>,
        user_prompt: Option<&str>,
    ) -> String {
        let conv_id = chat_ui.then(|| read_recover(&self.current_conversation_id).clone());
        self.build_system_prompt_with_context_inner(
            active,
            chat_ui,
            chat_ui && self.voice_mode(),
            conv_id.as_deref(),
            workspace_override,
            user_prompt,
            true,
        )
    }

    fn build_system_prompt_with_context_inner(
        &self,
        active: &ProviderCandidate,
        chat_ui: bool,
        voice_only: bool,
        conv_id: Option<&str>,
        workspace_override: Option<&Path>,
        user_prompt: Option<&str>,
        include_ephemeral_ui_reports: bool,
    ) -> String {
        let memory_enabled = self.settings.is_memory_enabled();
        let memory_writes_paused = !self.settings.is_memory_writes_enabled();
        let all_mem = if memory_enabled {
            self.memory_store.get_all_memories()
        } else {
            Vec::new()
        };
        let (mut general, mut pref, mut learn, mut err) = (vec![], vec![], vec![], vec![]);
        for m in all_mem {
            match m.category {
                MemoryCategory::General => general.push(m),
                MemoryCategory::Preference => pref.push(m),
                MemoryCategory::Learning => learn.push(m),
                MemoryCategory::Error => err.push(m),
            }
        }
        let hb_additions = self.task_store.heartbeat_additions();
        let folders: Vec<String> = self
            .settings
            .shared_folders()
            .into_iter()
            .map(|f| f.path)
            .collect();
        let is_local_target =
            gestu_llm::catalog::is_local_endpoint(&active.service, &active.credentials);
        let (cat, loaded) = self.registry.catalog_sections_for(is_local_target);
        let notes = lock_recover(&self.pinned_notes).clone();
        let email_accounts: Vec<String> = self
            .email_store
            .list()
            .into_iter()
            .map(|a| a.email)
            .filter(|e| !e.trim().is_empty())
            .collect();
        let (effective_dynamic_ui, effective_vector_art) =
            chat_ui_flags(chat_ui, voice_only, self.settings.vector_art_enabled());
        let last_ui_issues = if effective_dynamic_ui && include_ephemeral_ui_reports {
            conv_id.and_then(|id| write_recover(&self.last_ui_issues).take(id))
        } else {
            None
        };
        let last_widget_report = if effective_dynamic_ui && include_ephemeral_ui_reports {
            conv_id.and_then(|id| write_recover(&self.last_widget_report).take(id))
        } else {
            None
        };
        let rt = ChatPromptRuntimeContext {
            platform: "Windows".into(),
            model_id: active.credentials.model_id.clone(),
            provider_name: active.service.display_name.to_string(),
        };
        let variant = if is_local_target {
            SystemPromptVariant::ChatLocal
        } else {
            SystemPromptVariant::ChatRemote
        };
        let active_ws = workspace_override
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.harness.workspace_root());
        let ws_opt = active_ws.is_dir().then_some(active_ws);
        let ws_skills =
            SkillManager::new(self.settings.clone(), self.data_dir.clone(), ws_opt.clone());
        let installed_skill_ids = ws_skills.enabled_skill_ids();
        let active_skill_ids = ws_skills.active_skill_ids_for(user_prompt, is_local_target);
        let workspace_hint = ws_opt.as_ref().map(|p| p.display().to_string());
        let mut prompt = build_chat_system_prompt(&ChatSystemPromptParams {
            variant: Some(variant),
            soul: &self.settings.soul_text(),
            has_tools: true,
            memory_enabled,
            memory_writes_paused,
            scheduling_enabled: self.settings.is_scheduling_enabled(),
            memory_instructions: &self.settings.memory_instructions(),
            general_memories: &general,
            preference_memories: &pref,
            learning_memories: &learn,
            error_memories: &err,
            heartbeat_additions: &hb_additions,
            shared_folders: &folders,
            on_managed_route: active.credentials.is_managed_route,
            tool_catalog_section: cat.as_deref(),
            loaded_tools_section: loaded.as_deref(),
            pinned_notes: (!notes.trim().is_empty()).then_some(notes.as_str()),
            runtime: Some(&rt),
            dynamic_ui: effective_dynamic_ui,
            vector_art: effective_vector_art,
            email_accounts,
            last_ui_issues,
            last_widget_report,
            installed_skill_ids: &installed_skill_ids,
            active_skill_ids: &active_skill_ids,
            user_prompt,
            workspace_hint: workspace_hint.as_deref(),
        });

        if chat_ui && voice_only {
            prompt.push_str("\n\n## Active Voice Conversation\n");
            prompt.push_str(
                "The user is speaking with you live in voice chat mode and will hear your reply spoken aloud by an on-device voice synthesizer. \
                 Lead with the answer. Speak naturally. Honor a requested short reply exactly. For a simple click and acknowledgment, use finish:true. \
                 Reply in natural spoken prose only — do not emit `gestu-ui`, `gestu-widget`, or `gestu-art` blocks, bullet lists, markdown tables, em dashes, tildes, or raw code/file paths unless the user specifically asks to display them on screen (and if you show code or a table on screen, open with a brief spoken summary in plain English). \
                 Do not call memory_log or memory_learn during hands-free voice turns unless the user explicitly asks you to save a memory (they require manual UI approval and stall voice replies).",
            );
        }

        // Hierarchical workspace instructions (`GESTU.md` / `AGENTS.md` / `CLAUDE.md` / `.claude/rules/*.md`)
        // plus workspace & global skills & auto-triggered skill instructions.
        if let Some(ws) = ws_opt.as_deref()
            && let Some(ws_inst) = gestu_tools::harness::render_workspace_instructions(ws)
        {
            prompt.push_str("\n\n");
            prompt.push_str(&ws_inst);
        }
        if let Some(skill_sec) = ws_skills.render_prompt_section_for(user_prompt, is_local_target) {
            prompt.push_str("\n\n");
            prompt.push_str(&skill_sec);
        }
        prompt
    }

    pub fn add_service_instance(&self, service_id: &str) -> ServiceInstance {
        let iid = self.settings.generate_instance_id(service_id);
        let svc = service_by_id(service_id);
        if let Some(def) = svc.default_model {
            self.settings.set_instance_model_id(&iid, def);
        }
        let mut list = self.settings.configured_service_instances();
        let inst = ServiceInstance {
            instance_id: iid.clone(),
            service_id: service_id.to_string(),
        };
        list.push(inst.clone());
        self.settings.set_configured_service_instances(&list);
        self.settings.set_current_service_id(&iid);
        self.chat_model_changed();
        let _ = self.ui_tx.send(UiNotification::Refresh);
        inst
    }

    pub fn remove_service_instance(&self, instance_id: &str) {
        if !self.settings.remove_instance_settings(instance_id) {
            let _ = self.ui_tx.send(UiNotification::StatusMessage(
                "Could not remove the provider. Please try again.".into(),
            ));
            return;
        }
        if self.settings.current_service_id() == instance_id {
            self.repair_provider_selection();
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    /// Local `.gguf` models across all model folders, from a short-lived cache: the UI asks every
    /// frame and a large library on a spinning disk is not free to walk.
    pub fn list_local_gguf_models(&self) -> Vec<LocalModelEntry> {
        crate::model_picker::cached_local_models(&self.local_llama)
    }

    pub fn import_local_gguf(&self, src: &Path) -> Result<LocalModelEntry, String> {
        let imported = self
            .local_llama
            .import_model(src)
            .map_err(|e| e.to_string())?;
        crate::model_picker::invalidate_model_scan();
        let entry = self
            .local_llama
            .discover_model_entries()
            .into_iter()
            .find(|e| e.id == imported.id)
            .unwrap_or_else(|| {
                let size_mb = (imported.size_bytes / (1024 * 1024)).max(1) as u32;
                LocalModelEntry {
                    id: imported.id,
                    display_name: imported.display_name,
                    file_name: imported.file_name,
                    file_path: Some(imported.file_path),
                    size_bytes: imported.size_bytes,
                    download_url: String::new(),
                    sha256: String::new(),
                    gpu_memory_mb: (size_mb / 4).max(300),
                    default_context_tokens: 8_192,
                    max_context_tokens: 32_768,
                    kv_per_token_bytes: 50_000,
                    is_recommended: false,
                    is_imported: true,
                    format: "GGUF".into(),
                    quantization: imported.quantization,
                    architecture: None,
                    supports_vision: imported.mmproj_path.is_some(),
                    mmproj_path: imported.mmproj_path,
                }
            });
        let _ = self.ui_tx.send(UiNotification::StatusMessage(format!(
            "Imported local model: {}",
            entry.display_name
        )));
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(entry)
    }

    pub fn delete_local_gguf(&self, id: &str) -> Result<(), String> {
        self.local_llama
            .delete_model(id)
            .map_err(|e| e.to_string())?;
        crate::model_picker::invalidate_model_scan();
        let mut cfg = self.settings.local_engine_launch_config();
        if cfg.selected_local_model_id == id {
            cfg.selected_local_model_id.clear();
            self.settings.set_local_engine_launch_config(&cfg);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(())
    }

    pub fn unload_local_llama(&self) {
        let llama = self.local_llama.clone();
        let ui_tx = self.ui_tx.clone();
        self.runtime.spawn(async move {
            llama.shutdown().await;
            let _ = ui_tx.send(UiNotification::StatusMessage(
                "Local llama-server unloaded".into(),
            ));
            let _ = ui_tx.send(UiNotification::Refresh);
        });
    }

    pub fn list_tts_voices(&self) -> Vec<String> {
        read_recover(&self.tts_voices_cache).clone()
    }

    pub fn test_tts_speak(&self, sample: &str) {
        if self.voice_mode() || self.is_dictating.load(Ordering::SeqCst) {
            let _ = self.ui_tx.send(UiNotification::StatusMessage(
                "End the microphone session before testing a voice.".into(),
            ));
            return;
        }
        let text = if sample.trim().is_empty() {
            "Hello from Gestu on Windows.".to_string()
        } else {
            sample.trim().to_string()
        };
        let sherpa_req = self.active_sherpa_request();
        let voice = {
            let v = self.speech_voice();
            if v.trim().is_empty() { None } else { Some(v) }
        };
        let speed = self.settings.tts_speed();
        let pitch = self.settings.tts_pitch();
        let tts = self.tts.clone();
        let ui_tx = self.ui_tx.clone();
        self.runtime.spawn(async move {
            let res = if let Some(req) = sherpa_req {
                tts.speak_with_sherpa(&text, &req).await
            } else {
                tts.speak_with_model(&text, voice.as_deref(), speed, pitch, None)
                    .await
            };
            if let Err(err) = res {
                let _ = ui_tx.send(UiNotification::StatusMessage(format!(
                    "TTS test failed: {err}"
                )));
            }
            let _ = ui_tx.send(UiNotification::Refresh);
        });
    }

    pub fn usage_stats_summary(&self) -> (usize, i64, i64, f64) {
        let convs = read_recover(&self.saved_conversations);
        let mut assistant_msgs: usize = 0;
        let mut total_in: i64 = 0;
        let mut total_out: i64 = 0;
        let mut total_cost: f64 = 0.0;
        for conv in convs.iter() {
            for msg in &conv.messages {
                if msg.role.eq_ignore_ascii_case("assistant") {
                    assistant_msgs += 1;
                    if let Some(stat) = &msg.stat {
                        let inp = stat.input_tokens.max(0);
                        let out = stat.output_tokens.max(0);
                        total_in = total_in.saturating_add(inp);
                        total_out = total_out.saturating_add(out);
                        if let Some(usd) =
                            estimate_cost_usd(&stat.service_id, &stat.model_id, inp, out, 0)
                        {
                            total_cost += usd;
                        }
                    }
                }
            }
        }
        (assistant_msgs, total_in, total_out, total_cost)
    }

    pub fn reorder_service_instance(&self, instance_id: &str, delta: isize) {
        let mut list = self.settings.configured_service_instances();
        let Some(pos) = list.iter().position(|i| i.instance_id == instance_id) else {
            return;
        };
        if list.len() <= 1 || delta == 0 {
            return;
        }
        let max_idx = (list.len() - 1) as isize;
        let target = (pos as isize + delta).clamp(0, max_idx) as usize;
        if target == pos {
            return;
        }
        let item = list.remove(pos);
        list.insert(target, item);
        self.settings.set_configured_service_instances(&list);
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn apply_onboarding(&self, draft: &OnboardingDraft) {
        let privacy_changed = self.settings.total_privacy_mode() != draft.total_privacy;
        self.settings.set_total_privacy_mode(draft.total_privacy);
        if privacy_changed {
            self.relay_control.request();
        }
        self.settings
            .set_read_replies_aloud(draft.read_replies_aloud);
        // S50: update checks are an explicit setup choice (opt-in during
        // onboarding); the startup check picks this up on next launch.
        self.settings
            .set_update_check_enabled(draft.auto_update_check);
        self.settings.set_first_night_completed(true);

        if (draft.prefer_local || draft.total_privacy)
            && !self
                .settings
                .configured_service_instances()
                .iter()
                .any(|i| service_by_id(&i.service_id).is_on_device)
        {
            self.add_service_instance("litert");
        } else if !draft.total_privacy
            && !draft.prefer_local
            && let Some(provider_id) = draft.api_key_provider.as_deref()
            && provider_id != "gestu-pro"
        {
            let _ = self
                .ui_tx
                .send(UiNotification::EditApiProvider(provider_id.into()));
            *write_recover(&self.active_settings_section) = SettingsSection::Services;
            *write_recover(&self.active_route) = AppRoute::Settings;
        } else if !draft.total_privacy
            && !draft.prefer_local
            && draft.api_key_provider.as_deref() == Some("gestu-pro")
        {
            // Pro is bought, not configured: land on the Pro card's plans.
            *write_recover(&self.active_settings_section) = SettingsSection::Services;
            *write_recover(&self.active_route) = AppRoute::Settings;
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    /// Builds a per-dispatch tool registry rooted at `root` (Wave-2 three-roots fix).
    ///
    /// Shares the global registry's builtin tools, MCP tools, and result store via
    /// `ToolRegistry::with_context`; only the context changes. The fs tools in the
    /// returned registry are confined to `root` (the single `ctx.workspace_dir`), and
    /// the shell tool runs with cwd `root`, so prompt text, shell cwd, and fs roots
    /// agree. Normal chat and scheduler turns keep using the global `self.registry`
    /// unchanged.
    pub fn build_tool_registry_for_root(
        &self,
        root: PathBuf,
        conversation_id: Option<String>,
    ) -> ToolRegistry {
        let ctx = tool_context_for_root(self.registry.context.as_ref(), root, conversation_id);
        self.registry.with_context(ctx)
    }

    fn run_harness_agent_prompt(self: &Arc<Self>, prompt: String) {
        let turn_rt = self.harness_runtime();
        if turn_rt.begin() {
            self.harness.append_transcript(
                HarnessEntryRole::System,
                "A Harness run is already active. Click Take Over / Pause (Esc ×2) to stop it first.",
            );
            return;
        }
        turn_rt.reset_for_turn();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        turn_rt.set_cancel(cancel_tx);
        self.harness.set_agent_running(true);

        let workspace_root = self.harness.workspace_root();
        let sandbox = self.harness.sandbox_mode();
        let plan_mode = self.harness.plan_mode();
        let instructions = self.harness.instructions();
        let harness_conv_id = self
            .settings
            .current_conversation_id()
            .unwrap_or_else(|| HARNESS_RUNTIME_ID.to_string());
        self.harness
            .set_todo_conversation_id(Some(harness_conv_id.clone()));
        if sandbox.is_desktop_control() {
            self.harness.reset_desktop_trace_for_turn();
        }
        let transcript = self.harness.transcript();

        let this = Arc::clone(self);
        let ws_for_ev = workspace_root.clone();
        self.runtime.spawn(async move {
            struct HarnessTurnGuard {
                rt: Arc<TurnRuntime>,
                harness: Arc<HarnessWorkspaceState>,
            }
            impl Drop for HarnessTurnGuard {
                fn drop(&mut self) {
                    self.rt.finish_turn();
                    self.harness.set_agent_running(false);
                }
            }
            let _turn_guard = HarnessTurnGuard {
                rt: turn_rt.clone(),
                harness: this.harness.clone(),
            };

            let candidates = this.build_candidates();
            if candidates.is_empty() {
                this.harness.append_transcript(
                    HarnessEntryRole::System,
                    "No AI provider configured. Open Settings -> Services or Local AI to add a provider or local model.",
                );
                return;
            }

            let mut sys_prompt = this.build_system_prompt_with_context(
                &candidates[0],
                false,
                Some(&workspace_root),
                Some(&prompt),
            );
            if sandbox.is_desktop_control() {
                sys_prompt.push_str("\n\n");
                sys_prompt.push_str(gestu_llm::prompt::DESKTOP_HARNESS_PROMPT_SECTION);
                sys_prompt.push_str(&format!(
                    "\n- Active harness mode: {} (live desktop tools enabled via consent gates; workspace file mutations and PowerShell are protected).\n- Plan mode: {}\n",
                    sandbox.label(),
                    if plan_mode {
                        "ON (outline steps clearly before executing desktop actions)"
                    } else {
                        "OFF"
                    }
                ));
            } else {
                sys_prompt.push_str("\n\n## Gestu Harness Coding Workspace\n");
                sys_prompt.push_str(&format!(
                    "- Active workspace directory: {}\n- Sandbox mode: {}\n- Plan mode: {}\n- Skill authoring: When asked to create or update a skill, call `skill_create(name, description, instructions, triggers?, scope?)` directly (`scope=\"workspace\"` saves under `.gestu-harness/skills/<name>/SKILL.md`; `scope=\"global\"` installs for all chats and workspaces).\n",
                    workspace_root.display(),
                    sandbox.label(),
                    if plan_mode {
                        "ON (call submit_plan with your steps and wait for approval before modifying files)"
                    } else {
                        "OFF"
                    }
                ));
                if matches!(sandbox, HarnessSandboxMode::ReadOnly) {
                    sys_prompt.push_str(
                        "- Sandbox policy: READ-ONLY. Do not write, delete, or mutate workspace files.\n",
                    );
                }
                if !instructions.is_empty() {
                    sys_prompt.push_str("\n### Workspace Instructions (GESTU.md)\n");
                    for inst in &instructions {
                        sys_prompt.push_str(&format!(
                            "\n#### {} ({})\n{}\n",
                            inst.file_name,
                            inst.path.display(),
                            inst.content.trim()
                        ));
                    }
                }
            }

            // Convert recent Harness transcript entries into ChatMessage history
            let mut history: Vec<ChatMessage> = transcript
                .iter()
                .filter_map(|e| {
                    let role = match e.role {
                        HarnessEntryRole::User => ChatRole::User,
                        HarnessEntryRole::Assistant => ChatRole::Assistant,
                        HarnessEntryRole::System => return None,
                    };
                    Some(ChatMessage {
                        id: e.id.clone(),
                        role,
                        parts: vec![MessagePart::Text(e.content.clone())],
                        attachments: Vec::new(),
                        ui_submission: None,
                        pending: false,
                        fallback_service_name: None,
                        status_note: false,
                        responses_id: None,
                        timestamp_epoch_ms: e.timestamp_epoch_ms,
                        stat: None,
                        created_files: Vec::new(),
                    })
                })
                .collect();
            let needs_prompt_push = history
                .last()
                .is_none_or(|m| m.role != ChatRole::User || m.text().trim() != prompt.trim());
            if needs_prompt_push {
                history.push(ChatMessage {
                    id: Uuid::new_v4().to_string(),
                    role: ChatRole::User,
                    parts: vec![MessagePart::Text(prompt)],
                    attachments: Vec::new(),
                    ui_submission: None,
                    pending: false,
                    fallback_service_name: None,
                    status_note: false,
                    responses_id: None,
                    timestamp_epoch_ms: Utc::now().timestamp_millis(),
                    stat: None,
                    created_files: Vec::new(),
                });
            }

            // Append compact live browser & desktop context to the trailing transient user message
            // (NEVER mutating the system prompt, preserving KV prefix cache).
            let mut ephemeral_notes: Vec<String> = Vec::new();
            if let Some(browser_note) = crate::browser_pane::format_browser_state_for_model() {
                ephemeral_notes.push(browser_note);
            }
            if let Some(desktop_note) = this.format_desktop_state_for_model() {
                ephemeral_notes.push(desktop_note);
            }
            if !ephemeral_notes.is_empty() {
                append_tail_note_to_last_user(&mut history, &ephemeral_notes.join("\n\n"));
            }

            // Per-dispatch registry rooted at the harness workspace: the system prompt above
            // names `workspace_root`, the shell tool's cwd is `ctx.workspace_dir`, and the fs
            // tools are confined to that same root — one root for the whole harness turn.
            let harness_registry =
                this.build_tool_registry_for_root(workspace_root.clone(), Some(harness_conv_id));

            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<TurnEvent>();
            let harness_ev = this.harness.clone();
            let ws_ev = ws_for_ev.clone();
            let rt_ev = turn_rt.clone();
            let ui_tx_ev = this.ui_tx.clone();
            let fwd = tokio::spawn(async move {
                let mut got_reply = false;
                while let Some(ev) = ev_rx.recv().await {
                    match ev {
                        TurnEvent::Status(status) => {
                            rt_ev.set_status(status);
                            let _ = ui_tx_ev.send(UiNotification::Refresh);
                        }
                        TurnEvent::TextDelta(delta) => {
                            rt_ev.append_text(&delta);
                        }
                        TurnEvent::ReasoningDelta(delta) => {
                            rt_ev.append_reasoning(&delta);
                        }
                        TurnEvent::ToolCallStarted {
                            id,
                            name,
                            arguments,
                        } => {
                            rt_ev.start_tool(id, name.clone(), &arguments);
                            let arg_preview: String = arguments.chars().take(120).collect();
                            harness_ev.append_transcript(
                                HarnessEntryRole::System,
                                format!("Running `{name}` {arg_preview}"),
                            );
                        }
                        TurnEvent::ToolCallFinished {
                            id,
                            name,
                            content,
                            succeeded,
                            ..
                        } => {
                            rt_ev.finish_tool(&id, &name);
                            if succeeded && name.starts_with("desktop_") {
                                let target_win = extract_desktop_window_hint(&content);
                                harness_ev.record_desktop_action(target_win, name.clone());
                            }
                            if succeeded && name == "todo_write" {
                                let _ = ui_tx_ev.send(UiNotification::Refresh);
                            }
                            if succeeded && matches!(name.as_str(), "skill_create" | "skill_delete")
                            {
                                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&content)
                                    && let Some(p) = val.get("path").and_then(|v| v.as_str())
                                {
                                    let pb = PathBuf::from(p);
                                    if pb.is_file() && pb.starts_with(&ws_ev) {
                                        harness_ev.record_modified_file(pb);
                                    }
                                }
                                harness_ev.reload_workspace_metadata();
                            }
                            if succeeded
                                && matches!(name.as_str(), "fs_write" | "fs_edit" | "apply_patch")
                            {
                                // Extract touched path(s) so Follow: ON & Inspector stay live.
                                for line in content.lines() {
                                    for prefix in ["Added: ", "Updated: ", "Wrote ", "Edited "] {
                                        if let Some(rest) = line.strip_prefix(prefix) {
                                            let path_token = rest
                                                .split(" (")
                                                .next()
                                                .unwrap_or(rest)
                                                .trim()
                                                .trim_end_matches('.');
                                            let candidate = PathBuf::from(path_token);
                                            let full = if candidate.is_absolute() {
                                                candidate
                                            } else {
                                                ws_ev.join(candidate)
                                            };
                                            if full.is_file() {
                                                harness_ev.record_modified_file(full);
                                            }
                                        }
                                    }
                                }
                                harness_ev.reload_workspace_metadata();
                            }
                        }
                        TurnEvent::MessageAppended(msg) => {
                            rt_ev.note_public_message(&msg);
                            rt_ev.clear_stream_deltas();
                            if msg.role == ChatRole::Assistant {
                                let txt = msg.text();
                                if !txt.trim().is_empty() {
                                    harness_ev.append_transcript(HarnessEntryRole::Assistant, txt);
                                    got_reply = true;
                                }
                            }
                        }
                        TurnEvent::Failed(err) => {
                            harness_ev.append_transcript(
                                HarnessEntryRole::System,
                                format!("Agent turn failed: {err}"),
                            );
                        }
                        _ => {}
                    }
                }
                got_reply
            });

            let turn_hooks = gestu_tools::hooks::WorkspaceTurnHooks::new(
                ws_for_ev.clone(),
                this.data_dir.clone(),
                true,
                this.settings.total_privacy_mode(),
            );
            let turn_opts = TurnOptions {
                total_privacy: Some(this.settings.total_privacy_mode()),
                dry_run: Some(harness_effective_dry_run(
                    this.settings.dry_run_mode(),
                    sandbox,
                )),
                steering_queue: Some(turn_rt.steering_queue.as_ref()),
                hooks: Some(&turn_hooks),
                wire_tap_agent: Some(if sandbox.is_desktop_control() {
                    "main/harness-desktop".to_string()
                } else {
                    "main/harness".to_string()
                }),
                ..Default::default()
            };

            let desktop_exec;
            let executor_ref: &dyn ToolExecutor = if sandbox.is_desktop_control() {
                desktop_exec = DesktopControlHarnessExecutor::new(harness_registry);
                &desktop_exec
            } else {
                &harness_registry
            };

            let res = this
                .engine
                .run_turn_with_options(
                    TurnParams {
                        candidates,
                        history,
                        system_prompt: Some(sys_prompt),
                        request_timeout: Some(Duration::from_secs(180)),
                        allow_tools: true,
                    },
                    Some(executor_ref),
                    Some(&ev_tx),
                    Some(&cancel_rx),
                    turn_opts,
                )
                .await;
            drop(ev_tx);
            let got_reply = fwd.await.unwrap_or(false);

            match res {
                Err(LlmError::Cancelled) => {
                    this.harness.mark_desktop_paused(true);
                    this.harness.append_transcript(
                        HarnessEntryRole::System,
                        "Stopped — you have control.",
                    );
                }
                Err(LlmError::QuotaExceeded {
                    is_free_tier,
                    resets_at,
                    message,
                    ..
                }) => {
                    *write_recover(&this.quota_lockout) = Some(QuotaLockoutInfo {
                        is_free_tier,
                        resets_at,
                        message: message.clone(),
                    });
                    this.harness.append_transcript(
                        HarnessEntryRole::System,
                        format!("Quota exceeded: {message}"),
                    );
                }
                Err(err) if !got_reply => {
                    this.harness
                        .append_transcript(HarnessEntryRole::System, format!("Agent error: {err}"));
                }
                _ => {}
            }
            this.harness.reload_workspace_metadata();
            let _ = this.ui_tx.send(UiNotification::Refresh);
        });
    }

    /// S2b v0 dispatch wallclock budget. `WorkTask` has no budget field in
    /// the storage schema yet, so the interactive entry uses this fixed
    /// budget; a per-task field is a follow-up. There is deliberately no
    /// mid-turn token budget — the engine has no token-budget hook yet
    /// (deferred); wallclock via `TurnRuntime::cancel` is the v0 budget.
    /// Child dispatches are also deferred: a dispatch turn cannot spawn
    /// another dispatch in v0 (depth 1 only, enforced by there being no
    /// dispatch tool; see `gestu_tools::dispatch` module docs).
    pub const DISPATCH_MAX_WALLCLOCK_S: u64 = 1800;

    /// Preset resolution for a dispatch: the task's own `safety_preset`
    /// when set (parsed via [`SafetyPreset::from_name`], whose documented
    /// fallback for unknown values is Standard), else the settings default.
    fn dispatch_preset_for(
        task_preset: Option<&str>,
        settings_preset: SafetyPreset,
    ) -> SafetyPreset {
        match task_preset {
            Some(raw) if !raw.trim().is_empty() => SafetyPreset::from_name(raw),
            _ => settings_preset,
        }
    }

    /// Filesystem/branch-safe rendering of a task id (real ids are uuids;
    /// anything else is made safe instead of failing deep inside git).
    fn dispatch_path_segment(task_id: &str) -> String {
        let cleaned: String = task_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let cleaned = cleaned.trim_matches(['-', '.']);
        if cleaned.is_empty() {
            "task".to_string()
        } else {
            cleaned.to_string()
        }
    }

    fn dispatch_worktree_path(project_root: &Path, task_id: &str) -> PathBuf {
        project_root
            .join(".gestu-worktrees")
            .join(Self::dispatch_path_segment(task_id))
    }

    fn dispatch_branch_name(task_id: &str) -> String {
        format!("gestu/{}", Self::dispatch_path_segment(task_id))
    }

    // -- S3b: Projects UI (PM) glue ------------------------------------------
    // Thin, panic-free delegations to the PM storage layer
    // (`ConversationStore`, S1/S2). Snapshots degrade to empty on store
    // errors; the Projects screen (next wave) consumes these.

    /// Plain-words status label for the UI. See the free
    /// [`dispatch_status_label`] for the exact map.
    pub fn dispatch_status_label(status: &WorkTaskStatus) -> &'static str {
        dispatch_status_label(status)
    }

    /// Non-archived projects in storage order: `createdAt` ascending
    /// (then id), exactly as `list_projects(false)` returns — NOT
    /// `updated_at` descending; the UI sorts if it wants recency.
    pub fn projects_snapshot(&self) -> Vec<Project> {
        self.conversations_db
            .list_projects(false)
            .unwrap_or_default()
    }

    /// S4: stored browser URL for `project_id`, if any. Poison recovers
    /// to empty rather than panicking the UI thread.
    pub fn browser_url_for(&self, project_id: &str) -> Option<String> {
        self.browser_url_by_project
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(project_id)
            .cloned()
    }

    /// S4: remember `url` as `project_id`'s browser URL (in-memory, v1).
    /// Blank project ids/URLs are ignored.
    pub fn set_browser_url(&self, project_id: &str, url: &str) {
        if project_id.trim().is_empty() || url.trim().is_empty() {
            return;
        }
        self.browser_url_by_project
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(project_id.to_string(), url.to_string());
    }

    /// Tasks of one project in storage order (`createdAt` ascending).
    /// Active-first ordering is the UI's job, not done here. Unknown
    /// project ids / store errors yield an empty vec.
    pub fn project_tasks_snapshot(&self, project_id: &str) -> Vec<WorkTask> {
        self.conversations_db
            .list_work_tasks(project_id, None)
            .unwrap_or_default()
    }

    /// Create a project from a user-picked folder. See
    /// [`create_project_from_folder_in`] for derivation rules
    /// (name from folder, canonical root, current git branch when
    /// detectable, no remote URL yet, non-directory rejection) and
    /// why shared folders are NOT mutated.
    pub fn create_project_from_folder(&self, path: PathBuf) -> Result<Project, String> {
        if self.is_feature_locked(gestu_llm::pro::ProFeature::GestuBuild) {
            return Err(gestu_llm::pro::ProFeature::GestuBuild.locked_message());
        }
        let project = create_project_from_folder_in(&self.conversations_db, &path)?;
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(project)
    }

    /// Validate + persist a `Queued` dispatch task for `project_id`
    /// and spawn [`AppController::run_dispatch`] fire-and-forget on
    /// the controller runtime, returning the task id immediately
    /// (the UI must not block on the turn). Failures inside the turn
    /// already land the task in `Failed` (see `run_dispatch`); the
    /// spawned task only logs any returned error.
    ///
    /// Receiver is `&Arc<Self>` (the controller is always held as
    /// `Arc<Self>` after `initialize`) so the spawn can own a clone.
    /// Empty/blank prompts are rejected before anything is persisted
    /// or spawned; unknown projects are rejected, never panicked on.
    pub fn start_dispatch(
        self: &Arc<Self>,
        project_id: &str,
        title: &str,
        prompt: &str,
        preset: Option<SafetyPreset>,
    ) -> Result<String, String> {
        if self.is_feature_locked(gestu_llm::pro::ProFeature::GestuBuild) {
            return Err(gestu_llm::pro::ProFeature::GestuBuild.locked_message());
        }
        let prompt = validate_dispatch_prompt(prompt)?;
        match self.conversations_db.get_project(project_id) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err(
                    "That project couldn't be found. Pick a project and try again.".to_string(),
                );
            }
            Err(e) => {
                return Err(format!(
                    "Couldn't load your projects. Please try again. ({e})"
                ));
            }
        }
        let task = build_dispatch_work_task(project_id, title, prompt, preset);
        let task_id = task.id.clone();
        self.conversations_db
            .create_work_task(&task)
            .map_err(|e| format!("Couldn't save this dispatch. Please try again. ({e})"))?;
        self.spawn_dispatch_run(&task_id);
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(task_id)
    }

    /// S5: shared fire-and-forget spawn of `run_dispatch` on the
    /// controller runtime (factored out of `start_dispatch`;
    /// follow-up dispatches reuse it verbatim). Interactive entry:
    /// `unattended: false` (see `spawn_dispatch_run_inner`).
    pub fn spawn_dispatch_run(self: &Arc<Self>, task_id: &str) {
        self.spawn_dispatch_run_inner(task_id, false);
    }

    /// Startup recovery: jobs left `Running` by a previous process cannot
    /// resume mid-turn (their turns died with that process) — mark them
    /// `Failed` so the retry affordances apply. `Queued` jobs never started,
    /// so they simply resume via the normal dispatch spawn.
    pub fn recover_orphaned_tasks(self: &Arc<Self>) {
        let store = &self.conversations_db;
        let projects = store.list_projects(false).unwrap_or_default();
        for project in &projects {
            let tasks = store.list_work_tasks(&project.id, None).unwrap_or_default();
            for task in &tasks {
                match task.status {
                    WorkTaskStatus::Running => {
                        let _ = store.update_work_task_status(&task.id, WorkTaskStatus::Failed);
                        tracing::warn!(
                            task_id = %task.id,
                            "startup recovery: marked orphaned running job Failed"
                        );
                    }
                    WorkTaskStatus::Queued => {
                        self.spawn_dispatch_run(&task.id);
                    }
                    _ => {}
                }
            }
        }
    }

    /// S7a: `spawn_dispatch_run` with an explicit unattended flag,
    /// threaded into `run_dispatch_inner`'s `DispatchScope`. Scheduled
    /// and webhook dispatches pass `true`; interactive callers keep
    /// the `false` default above unchanged.
    pub fn spawn_dispatch_run_inner(self: &Arc<Self>, task_id: &str, unattended: bool) {
        let this = Arc::clone(self);
        let spawn_id = task_id.to_string();
        self.runtime.spawn(async move {
            if let Err(e) = this.run_dispatch_inner(&spawn_id, unattended).await {
                tracing::error!(task_id = %spawn_id, error = %e, "dispatch failed");
            }
        });
    }

    /// S7a: create + spawn a scoped dispatch for a scheduled task or a
    /// webhook trigger, returning the new dispatch id immediately.
    /// Synchronous like `start_dispatch` (the turn itself runs
    /// fire-and-forget via `spawn_dispatch_run_inner(.., true)`).
    ///
    /// Argument order mirrors the scheduler callback's values by name:
    /// `project_id`, `title`, `prompt`, `preset_id`. Validation lives
    /// in [`build_scheduled_work_task_in`] (missing/archived project →
    /// `"That project is no longer available."`, preset defaults to
    /// Standard, blank title → `"Scheduled job"`).
    pub fn run_scheduled_dispatch(
        self: &Arc<Self>,
        project_id: &str,
        title: &str,
        prompt: &str,
        preset_id: Option<&str>,
    ) -> Result<String, String> {
        let task = build_scheduled_work_task_in(
            &self.conversations_db,
            project_id,
            title,
            prompt,
            preset_id,
        )?;
        let task_id = task.id.clone();
        self.conversations_db
            .create_work_task(&task)
            .map_err(|e| format!("Couldn't save this scheduled job. Please try again. ({e})"))?;
        self.spawn_dispatch_run_inner(&task_id, true);
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(task_id)
    }

    /// S31: edit one scheduled task in place (mirrors the create path
    /// in `TaskStore::create_scheduled_task` / the Projects form):
    /// the prompt is validated like a dispatch prompt, the preset id
    /// is parsed exactly as in [`build_scheduled_work_task_in`]
    /// (unknown → Standard, `None` → Standard), and the stored row is
    /// rewritten via `TaskStore::update_scheduled_task` — which
    /// preserves its id, creation stamp and run state. The caller
    /// passes the already-form-validated `prompt`/`cron` and the
    /// title derived from that prompt (create stores
    /// `title_from_prompt(prompt)` as the description; a blank title
    /// keeps the stored one). Returns `Ok(false)` when the task no
    /// longer exists. Sends `Refresh` after a successful update.
    pub fn update_scheduled_task(
        &self,
        task_id: &str,
        project_id: &str,
        title: &str,
        prompt: &str,
        cron: &str,
        preset_id: Option<&str>,
    ) -> Result<bool, String> {
        let prompt = validate_dispatch_prompt(prompt)?;
        let preset = preset_id
            .map(SafetyPreset::from_name)
            .unwrap_or(SafetyPreset::Safe);
        let Some(mut task) = self
            .task_store
            .list_tasks()
            .into_iter()
            .find(|t| t.id == task_id)
        else {
            return Ok(false);
        };
        if !title.trim().is_empty() {
            task.description = title.trim().to_string();
        }
        task.prompt = prompt.to_string();
        task.cron = Some(cron.to_string());
        task.trigger = gestu_storage::models::TaskTrigger::Cron;
        task.project_id = Some(project_id.to_string());
        task.safety_preset = Some(preset.id().to_string());
        let updated = self
            .task_store
            .update_scheduled_task(&task)
            .map_err(|e| format!("Couldn't save this scheduled job. Please try again. ({e})"))?;
        if updated {
            let _ = self.ui_tx.send(UiNotification::Refresh);
        }
        Ok(updated)
    }

    /// S8b: start phone pairing (Settings → Developer → "Pair phone").
    /// Returns the TLS address, 6-digit code and fingerprint. The mobile server shares
    /// this controller's debug-bridge implementation, so phone and
    /// CLI semantics (presets, gates) are identical by construction.
    pub fn start_mobile_pairing(
        self: &Arc<Self>,
    ) -> Result<crate::mobile_server::LanOffer, String> {
        let weak_slot: Arc<RwLock<Option<std::sync::Weak<Self>>>> =
            Arc::new(RwLock::new(Some(Arc::downgrade(self))));
        let bridge: Arc<dyn DebugBridge> = Arc::new(ControllerDebugBridge { target: weak_slot });
        let data_dir = WindowsHost::data_dir();
        crate::mobile_server::start_pairing(self, bridge, &data_dir)
    }

    /// S8b: revoke a paired phone (its token stops working instantly).
    pub fn revoke_mobile_device(self: &Arc<Self>, device_id: &str) -> bool {
        let device = self
            .settings
            .paired_devices()
            .into_iter()
            .find(|d| d.id == device_id);
        let revoked = self.settings.revoke_paired_device(device_id);
        // S23 audit fix: a relay device must also die server-side —
        // deleting the local row alone left a live mailbox secret.
        if revoked && device.map(|d| d.transport == "relay").unwrap_or(false) {
            if let Some(pairing) = self.settings.relay_pairing() {
                if pairing.device_id.len() > 0 {
                    crate::personal_sync::disconnect(&self.settings);
                    self.settings.clear_relay_pairing();
                    self.relay_control.request();
                    self.runtime.spawn(async move {
                        if let Err(e) = crate::relay_client::revoke_relay(&pairing).await {
                            tracing::warn!("relay revoke on device revoke failed: {e}");
                        }
                    });
                }
            }
        }
        revoked
    }

    /// S16: start relay pairing (Settings → Developer → "Pair via
    /// relay"). Returns the 6-digit code to show the user; the claim
    /// poller inside completes pairing when the phone finishes.
    pub async fn start_relay_pairing(self: &Arc<Self>) -> Result<String, String> {
        crate::relay_client::start_relay_pairing(self).await
    }

    // --- S9d: side chat (ephemeral quick ask) ----------------------------

    pub fn side_chat_set_open(&self, open: bool) {
        self.side_chat
            .open
            .store(open, std::sync::atomic::Ordering::SeqCst);
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn side_chat_is_open(&self) -> bool {
        self.side_chat
            .open
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Borrowed context: newest 12 user/assistant texts from the active
    /// conversation, capped to ~12k chars total (each ≤2000 chars).
    fn side_context_pairs(&self) -> Vec<(ChatRole, String)> {
        let snapshot = {
            let guard = read_recover(&self.chat_messages);
            Arc::clone(&guard)
        };
        let mut pairs: Vec<(ChatRole, String)> = snapshot
            .iter()
            .rev()
            .take(24)
            .filter_map(|m| {
                let role = match m.role {
                    ChatRole::User => ChatRole::User,
                    ChatRole::Assistant => ChatRole::Assistant,
                    _ => return None,
                };
                let text: String = m.text().trim().chars().take(2000).collect();
                if text.is_empty() {
                    None
                } else {
                    Some((role, text))
                }
            })
            .collect();
        pairs.reverse();
        cap_side_context(pairs, 12_000)
    }

    /// Ask a side question: one tool-free turn borrowing the active
    /// conversation as context. Result lands only in side-chat state.
    pub fn ask_side_chat(self: &Arc<Self>, raw_prompt: String) {
        let prompt = raw_prompt.trim().to_string();
        if prompt.is_empty() {
            return;
        }
        if self
            .side_chat
            .busy
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        {
            let mut msgs = write_recover(&self.side_chat.messages);
            msgs.push((true, prompt.clone()));
        }
        *write_recover(&self.side_chat.streaming) = String::new();
        let _ = self.ui_tx.send(UiNotification::Refresh);

        let candidates = self.build_candidates();
        if candidates.is_empty() {
            write_recover(&self.side_chat.messages).push((
                false,
                "No AI provider configured. Open Settings → Services or Local AI to add one."
                    .into(),
            ));
            self.side_chat
                .busy
                .store(false, std::sync::atomic::Ordering::SeqCst);
            let _ = self.ui_tx.send(UiNotification::Refresh);
            return;
        }
        let mut history: Vec<ChatMessage> = self
            .side_context_pairs()
            .into_iter()
            .map(|(role, text)| ChatMessage {
                id: uuid::Uuid::new_v4().to_string(),
                role,
                parts: vec![MessagePart::Text(text)],
                attachments: Vec::new(),
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: chrono::Utc::now().timestamp_millis(),
                stat: None,
                created_files: Vec::new(),
            })
            .collect();
        history.push(ChatMessage {
            id: uuid::Uuid::new_v4().to_string(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text(prompt)],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: chrono::Utc::now().timestamp_millis(),
            stat: None,
            created_files: Vec::new(),
        });

        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<TurnEvent>();
            let side = this.side_chat.clone();
            let ui_tx = this.ui_tx.clone();
            let fwd = tokio::spawn(async move {
                let mut throttler = StreamRefreshThrottler::new(STREAM_REFRESH_INTERVAL);
                let mut final_text: Option<String> = None;
                while let Some(first_ev) = ev_rx.recv().await {
                    let mut coalesced = String::new();
                    let mut next_ev = Some(first_ev);
                    while let Some(ev) = next_ev {
                        match ev {
                            TurnEvent::TextDelta(t) => coalesced.push_str(&t),
                            TurnEvent::MessageAppended(msg) => {
                                if msg.role == ChatRole::Assistant {
                                    let txt = msg.text();
                                    if !txt.trim().is_empty() {
                                        final_text = Some(txt);
                                    }
                                }
                            }
                            TurnEvent::Failed(err) => {
                                final_text = Some(format!("Couldn't answer: {err}"));
                            }
                            _ => {}
                        }
                        next_ev = ev_rx.try_recv().ok();
                    }
                    if !coalesced.is_empty() {
                        write_recover(&side.streaming).push_str(&coalesced);
                        if throttler.on_delta(Instant::now()) {
                            let _ = ui_tx.send(UiNotification::Refresh);
                        }
                    }
                }
                if throttler.take_pending(Instant::now()) {
                    let _ = ui_tx.send(UiNotification::Refresh);
                }
                final_text
            });
            let turn_opts = TurnOptions {
                total_privacy: Some(this.settings.total_privacy_mode()),
                dry_run: Some(this.settings.dry_run_mode()),
                wire_tap_agent: Some("main/side-chat".to_string()),
                ..Default::default()
            };
            let _ = this
                .engine
                .run_turn_with_options(
                    TurnParams {
                        candidates,
                        history,
                        system_prompt: Some(
                            "You are answering a quick side question in Gestu. Be brief and \
                             direct. The conversation context is background only — do not \
                             continue it unless asked. No tools are available."
                                .into(),
                        ),
                        request_timeout: Some(std::time::Duration::from_secs(120)),
                        allow_tools: false,
                    },
                    Some(&*this.registry),
                    Some(&ev_tx),
                    None,
                    turn_opts,
                )
                .await;
            drop(ev_tx);
            let final_text = fwd.await.ok().flatten();
            let mut streaming = write_recover(&this.side_chat.streaming);
            let answer = final_text.unwrap_or_else(|| streaming.clone());
            *streaming = String::new();
            drop(streaming);
            if !answer.trim().is_empty() {
                write_recover(&this.side_chat.messages).push((false, answer));
            }
            this.side_chat
                .busy
                .store(false, std::sync::atomic::Ordering::SeqCst);
            let _ = this.ui_tx.send(UiNotification::Refresh);
        });
    }

    /// Queued consent-gate requests across all five gates (the
    /// approvals half of the needs-you strip).
    pub fn pending_approvals_count(&self) -> usize {
        self.gates.pending_count()
    }

    /// Dispatches waiting in `AwaitingReview` across all projects
    /// (the reviews half of the needs-you strip). See
    /// [`awaiting_review_count_in`] for the cross-project strategy.
    pub fn awaiting_review_count(&self) -> usize {
        awaiting_review_count_in(&self.conversations_db)
    }

    // -- S5: review backend ---------------------------------------------------

    /// Contained worktree root for a job (review file reveal paths).
    pub fn review_worktree_path(&self, task_id: &str) -> Option<PathBuf> {
        resolve_review_worktree_in(&self.conversations_db, task_id)
            .ok()
            .map(|(_, _, p)| p)
    }

    /// Parsed diff for the review view: tracked changes vs the task's
    /// `base_sha` (or HEAD), plus synthesized views of untracked files
    /// (bounded reads, canonical containment vs the worktree). All file
    /// content is read from the WORKTREE, never the main checkout.
    pub fn task_review_diff(
        &self,
        task_id: &str,
    ) -> Result<crate::ui::projects::ReviewDiff, String> {
        let (task, _project, worktree_path) =
            resolve_review_worktree_in(&self.conversations_db, task_id)?;
        let base = task
            .base_sha
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let raw = git::diff_text(&worktree_path, base)
            .map_err(|_| "Gestu couldn't load the changes for this job.".to_string())?;
        let mut diff = crate::ui::projects::parse_unified_diff(&raw);
        let known: HashSet<String> = diff.files.iter().map(|f| f.path.clone()).collect();

        // Untracked files never appear in `git diff`; expand directory
        // entries (porcelain collapses wholly-untracked dirs) and
        // synthesize an all-added view per file.
        let mut rel_files: Vec<String> = Vec::new();
        for rel in git::untracked_files(&worktree_path).unwrap_or_default() {
            let rel = rel.trim_end_matches('/');
            if rel.is_empty() {
                continue;
            }
            let full = worktree_path.join(rel);
            if full.is_dir() {
                expand_untracked_dir(&worktree_path, &full, 0, &mut rel_files);
            } else {
                rel_files.push(rel.to_string());
            }
        }
        for rel in rel_files {
            let posix = rel.replace('\\', "/");
            if known.contains(&posix) {
                continue;
            }
            let full = worktree_path.join(&rel);
            let bytes = read_contained_bounded(&worktree_path, &full);
            match bytes {
                Some(bytes) => {
                    diff.files
                        .push(crate::ui::projects::build_untracked_file(&posix, &bytes));
                }
                None => {
                    diff.files.push(crate::ui::projects::ReviewFile {
                        path: posix,
                        old_path: None,
                        is_new: true,
                        is_binary: false,
                        additions: 0,
                        deletions: 0,
                        hunks: Vec::new(),
                    });
                }
            }
        }
        Ok(diff)
    }

    /// Persist a review note (see `add_review_annotation_in`).
    #[allow(clippy::too_many_arguments)]
    pub fn add_review_annotation(
        &self,
        task_id: &str,
        path: Option<&str>,
        line: Option<i64>,
        side: Option<&str>,
        body: &str,
    ) -> Result<ReviewAnnotation, String> {
        let ann =
            add_review_annotation_in(&self.conversations_db, task_id, path, line, side, body)?;
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(ann)
    }

    /// Review notes for a task, unresolved first (empty on any error).
    pub fn list_review_annotations(&self, task_id: &str) -> Vec<ReviewAnnotation> {
        list_review_annotations_in(&self.conversations_db, task_id).unwrap_or_default()
    }

    /// Resolve (soft-delete) a note — the review card × action.
    pub fn remove_review_annotation(&self, annotation_id: &str) -> Result<(), String> {
        let matched = self
            .conversations_db
            .resolve_annotation(annotation_id)
            .map_err(|e| format!("Couldn't save this note. Please try again. ({e})"))?;
        if !matched {
            return Err("This note couldn't be found.".to_string());
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(())
    }

    /// "Ask for changes": persist a follow-up task (same worktree +
    /// same conversation + prev preset/base, prompt = annotation
    /// digest via `request_changes_in`), spawn it with
    /// `spawn_dispatch_run`, then — only once the spawn succeeded —
    /// resolve the consumed annotations and flip the previous task to
    /// `ChangesRequested` (immediately on spawn, documented).
    /// `run_dispatch` reuses the linked worktree/conversation, so the
    /// follow-up turn continues in place.
    pub fn request_changes(self: &Arc<Self>, task_id: &str) -> Result<String, String> {
        let outcome = request_changes_in(&self.conversations_db, task_id)?;
        let new_id = outcome.followup.id.clone();
        self.spawn_dispatch_run(&new_id);
        for ann_id in &outcome.annotation_ids {
            if let Err(e) = self.conversations_db.resolve_annotation(ann_id) {
                self.report_db_error("resolve consumed review annotation", &e);
            }
        }
        if let Err(e) = self
            .conversations_db
            .update_work_task_status(task_id, WorkTaskStatus::ChangesRequested)
        {
            self.report_db_error("mark task changes requested", &e);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(new_id)
    }

    /// S13: publish a kept job's branch (`git push -u origin <branch>`).
    /// Consent-gate first (mirrors `keep_changes`); stamps `pushed_at`
    /// on success. Requires the job to be on a real branch (kept work).
    pub async fn push_work_task(&self, task_id: &str) -> Result<(), String> {
        let (task, project, worktree_path) =
            resolve_review_worktree_in(&self.conversations_db, task_id)?;
        if task.pushed_at.is_some() {
            return Err("Already pushed.".to_string());
        }
        let branch = git::current_branch(&worktree_path)
            .map_err(|_| "Gestu couldn't check this job's branch. Please try again.".to_string())?
            .ok_or_else(|| {
                "This job isn't on a branch yet — keep its changes first.".to_string()
            })?;
        let folder = project_name_for_folder(Path::new(&project.root_path));
        let confirmed = self
            .gates
            .action
            .confirm_action(
                DestructiveActionType::HostFileWrite,
                "Publish changes to GitHub?",
                folder,
                vec![
                    ("Job".into(), task.title.clone()),
                    ("Branch".into(), branch.clone()),
                ],
                worktree_path.display().to_string(),
                task.conversation_id.clone(),
            )
            .await;
        if !confirmed {
            return Err("Nothing was changed.".to_string());
        }
        git::push(&worktree_path, None, Some(&branch))
            .map_err(|_| "Push failed. Please try again.".to_string())?;
        if let Err(e) = self
            .conversations_db
            .mark_work_task_pushed(task_id, chrono::Utc::now().timestamp_millis())
        {
            self.report_db_error("mark task pushed", &e);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(())
    }

    /// S13: open a pull request for a pushed job via `gh`. Gate-first;
    /// stores the returned PR URL/number on the task. Returns the URL.
    pub async fn create_pr_for_task(&self, task_id: &str) -> Result<String, String> {
        let (task, project, worktree_path) =
            resolve_review_worktree_in(&self.conversations_db, task_id)?;
        if task.pushed_at.is_none() {
            return Err("Push first, then open a pull request.".to_string());
        }
        if task.pr_url.is_some() {
            return Err("This job already has a pull request.".to_string());
        }
        let folder = project_name_for_folder(Path::new(&project.root_path));
        let confirmed = self
            .gates
            .action
            .confirm_action(
                DestructiveActionType::HostFileWrite,
                "Open a pull request?",
                folder,
                vec![("Job".into(), task.title.clone())],
                worktree_path.display().to_string(),
                task.conversation_id.clone(),
            )
            .await;
        if !confirmed {
            return Err("Nothing was changed.".to_string());
        }
        let url = git::create_pr(&worktree_path, &task.title, &task.prompt)
            .map_err(|_| "Pull request creation failed. Please try again.".to_string())?;
        let number = url.rsplit('/').next().and_then(|s| s.parse::<i64>().ok());
        if let Err(e) = self.conversations_db.update_work_task_links(
            task_id,
            task.conversation_id.as_deref(),
            task.worktree_id.as_deref(),
            Some(&url),
            number.or(task.pr_number),
            task.base_sha.as_deref(),
        ) {
            self.report_db_error("save pull request link", &e);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(url)
    }

    /// "Keep changes": consent-gate FIRST (mirrors the `fs_write`
    /// confirmation pattern in `scoped_fs::confirm_fs_write`), then
    /// `git add -A` + commit `"Gestu: <task title>"` in the WORKTREE,
    /// then fast-forward merge the job branch into the checked-out
    /// branch of the ORIGINAL folder (S24) so the kept work lands in
    /// the user's project, not only in the job copy. Async because
    /// the gate is; the UI spawns it on the runtime. The task lands
    /// in `Done` either way once the commit succeeds (retrying Keep
    /// would hit "nothing to commit"); if the merge is skipped or
    /// fails, the returned error says so in plain language (no raw
    /// git stderr) and the commit stays reachable via the job branch.
    pub async fn keep_changes(&self, task_id: &str) -> Result<(), String> {
        let (task, project, worktree_path) =
            resolve_review_worktree_in(&self.conversations_db, task_id)?;
        let folder = project_name_for_folder(Path::new(&project.root_path));
        let summary = format!("Keep changes in {folder}? Gestu will save them to your project.");
        let confirmed = self
            .gates
            .action
            .confirm_action(
                DestructiveActionType::HostFileWrite,
                summary,
                folder.clone(),
                vec![("Job".into(), task.title.clone())],
                worktree_path.display().to_string(),
                task.conversation_id.clone(),
            )
            .await;
        if !confirmed {
            return Err("Nothing was changed.".to_string());
        }
        git::add_all(&worktree_path)
            .map_err(|_| "Gestu couldn't keep those changes. Please try again.".to_string())?;
        match git::commit(&worktree_path, &format!("Gestu: {}", task.title)) {
            Ok(()) => {}
            Err(e) if e == "nothing to commit" => {
                // Already committed by an earlier Keep attempt whose merge
                // was skipped — fall through and merge the existing commit
                // instead of dead-ending the retry.
            }
            Err(_) => {
                return Err("Gestu couldn't keep those changes. Please try again.".to_string());
            }
        }
        // S24: merge the job branch back into the original folder.
        // `Some(reason)` = merge skipped/failed with a plain-language
        // reason; `None` = merged (or already up to date via ff-only).
        // Raw git errors are discarded here — never shown to the user.
        let original = Path::new(&project.root_path);
        let merge_skip_reason: Option<&'static str> = (|| {
            let job_branch = match git::current_branch(&worktree_path) {
                Ok(Some(b)) => b,
                Ok(None) => return Some("Your original folder has no branch checked out."),
                Err(_) => {
                    return Some("Your folder moved on since this job started (or has conflicts).");
                }
            };
            let target_branch = match git::current_branch(original) {
                Ok(Some(b)) => b,
                Ok(None) => return Some("Your original folder has no branch checked out."),
                Err(_) => {
                    return Some("Your folder moved on since this job started (or has conflicts).");
                }
            };
            if job_branch == target_branch {
                return Some("Your folder moved on since this job started (or has conflicts).");
            }
            match git::is_dirty(original) {
                Ok(true) => return Some("Your original folder has unsaved changes."),
                Ok(false) => {}
                Err(_) => {
                    return Some("Your folder moved on since this job started (or has conflicts).");
                }
            }
            match git::merge_ff_only(original, &job_branch) {
                Ok(()) => None,
                Err(_) => {
                    // The base branch moved on (unrelated commits since the
                    // job forked): a clean no-ff merge still lands the job's
                    // changes; abort on any conflict and report the skip.
                    let msg = format!("Gestu keep: {}", task.title);
                    match git::merge_no_ff(original, &job_branch, &msg) {
                        Ok(()) => None,
                        Err(_) => {
                            git::merge_abort(original);
                            Some("Your folder moved on since this job started (or has conflicts).")
                        }
                    }
                }
            }
        })();
        // Done even when the merge was skipped: the commit is safe on
        // the job branch, and retrying Keep would hit the
        // "nothing to commit" trap.
        if let Err(e) = self
            .conversations_db
            .update_work_task_status(task_id, WorkTaskStatus::Done)
        {
            self.report_db_error("mark task done after keep changes", &e);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
        match merge_skip_reason {
            None => Ok(()),
            Some(reason) => Err(format!(
                "Changes are saved in the job copy, but they were not merged into your folder yet. {reason} Your work is safe — open the job branch in your folder's Git tools to merge it manually."
            )),
        }
    }

    /// Clear every finished job (Done/Cancelled) in one project: consent-gate
    /// first, then remove each job's worktree + branch and delete its task,
    /// worktree, and annotation rows. Jobs still needing an answer
    /// (AwaitingReview/Running/Queued/Failed) are never touched. Returns the
    /// number of jobs cleared. Conversation transcripts are kept.
    pub async fn clear_finished_jobs(&self, project_id: &str) -> Result<usize, String> {
        let project = self
            .conversations_db
            .get_project(project_id)
            .map_err(|_| "Gestu couldn't load that project.".to_string())?
            .ok_or_else(|| "That project couldn't be found.".to_string())?;
        let finished: Vec<WorkTask> = self
            .conversations_db
            .list_work_tasks(project_id, None)
            .unwrap_or_default()
            .into_iter()
            .filter(|t| matches!(t.status, WorkTaskStatus::Done | WorkTaskStatus::Cancelled))
            .collect();
        if finished.is_empty() {
            return Ok(0);
        }
        let folder = project_name_for_folder(Path::new(&project.root_path));
        let summary = format!(
            "Clear {} finished job{} in {folder}? Their worktrees and branches will be removed. Running and awaiting-review jobs stay.",
            finished.len(),
            if finished.len() == 1 { "" } else { "s" }
        );
        let confirmed = self
            .gates
            .action
            .confirm_action(
                DestructiveActionType::HostFileWrite,
                summary,
                folder,
                vec![("Finished jobs".into(), finished.len().to_string())],
                project.root_path.clone(),
                None,
            )
            .await;
        if !confirmed {
            return Err("Nothing was cleared.".to_string());
        }
        let root = Path::new(&project.root_path);
        let worktrees = self
            .conversations_db
            .list_worktrees(project_id)
            .unwrap_or_default();
        let mut cleared = 0usize;
        for task in &finished {
            if let Some(wt_id) = task.worktree_id.as_deref() {
                if let Some(row) = worktrees.iter().find(|w| w.id == wt_id) {
                    if let Ok(contained) = contained_worktree_path(root, Path::new(&row.path)) {
                        let _ = git::remove_worktree(root, &contained, true);
                    }
                    let _ = git::delete_branch(root, &row.branch);
                }
                let _ = self.conversations_db.delete_worktree(wt_id);
            }
            let _ = self
                .conversations_db
                .delete_review_annotations_for_task(&task.id);
            match self.conversations_db.delete_work_task(&task.id) {
                Ok(true) => cleared += 1,
                Ok(false) => {}
                Err(e) => self.report_db_error("clear finished job row", &e),
            }
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(cleared)
    }

    /// "Undo…": consent-gate first, then discard every uncommitted
    /// worktree change (`git restore` + `git clean -fd`) and land the
    /// task in `Cancelled` (the job is effectively abandoned).
    pub async fn undo_worktree_changes(&self, task_id: &str) -> Result<(), String> {
        let (task, project, worktree_path) =
            resolve_review_worktree_in(&self.conversations_db, task_id)?;
        let folder = project_name_for_folder(Path::new(&project.root_path));
        let confirmed = self
            .gates
            .action
            .confirm_action(
                DestructiveActionType::HostFileDelete,
                "Discard all changes in the safe copy?",
                folder.clone(),
                vec![("Job".into(), task.title.clone())],
                worktree_path.display().to_string(),
                task.conversation_id.clone(),
            )
            .await;
        if !confirmed {
            return Err("Nothing was changed.".to_string());
        }
        git::restore_worktree(&worktree_path)
            .map_err(|_| "Gestu couldn't undo those changes. Please try again.".to_string())?;
        if let Err(e) = self
            .conversations_db
            .update_work_task_status(task_id, WorkTaskStatus::Cancelled)
        {
            self.report_db_error("mark task cancelled after undo", &e);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(())
    }

    /// S16-editor: save an edited Harness Files-preview file. Order:
    /// Read-Only sandbox block, 256KB cap, canonical containment vs the
    /// harness workspace root — all BEFORE the consent gate (no prompt
    /// for a save that cannot proceed); gate FIRST, then write
    /// (mirrors `keep_changes`). Denial -> `"Nothing was changed."`.
    pub async fn save_harness_file(&self, path: &Path, content: &str) -> Result<(), String> {
        if !self.harness.sandbox_mode().allows_file_writes() {
            return Err(
                "Read-Only / Desktop Control mode: switch to Workspace or Full Access to edit files."
                    .to_string(),
            );
        }
        if content.len() > 256 * 1024 {
            return Err("File is too large to save here.".to_string());
        }
        let root = self.harness.workspace_root();
        let target = contained_save_path(&root, path)?;
        let file_name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let confirmed = self
            .gates
            .action
            .confirm_action(
                DestructiveActionType::HostFileWrite,
                "Save changes to this file?",
                project_name_for_folder(&root),
                vec![("File".into(), file_name)],
                target.display().to_string(),
                self.settings.current_conversation_id(),
            )
            .await;
        if !confirmed {
            return Err("Nothing was changed.".to_string());
        }
        // S25 audit fix: re-verify containment AFTER the gate await —
        // a path component swapped for a junction while the prompt was
        // open must not redirect the write. (Residual: a same-user
        // process racing between this check and fs::write can still
        // swap; closing that needs handle-based no-follow writes.)
        let target = contained_save_path(&root, path)?;
        std::fs::write(&target, content).map_err(|_| "Nothing was changed.".to_string())?;
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(())
    }

    /// Total things waiting on the user: pending approvals + reviews.
    /// The UI may also show the two sub-counts separately.
    pub fn needs_you_count(&self) -> usize {
        self.pending_approvals_count() + self.awaiting_review_count()
    }

    /// S2b/S7a: run ONE dispatch turn for a `WorkTask` ("dispatch") and return
    /// when it settles. `unattended` is threaded into the
    /// [`DispatchScope`] below (scheduled/webhook runs pass `true`;
    /// the preset matrix in gestu-tools then fails unattended
    /// Safe/Standard shell/network closed):
    ///
    /// 1. Load the task; preset = task override or settings default.
    /// 2. Resolve the worktree — the task's linked worktree, or a freshly
    ///    created git worktree at `<project_root>/.gestu-worktrees/<task>`
    ///    on branch `gestu/<task>` from `HEAD` (persisted + linked with
    ///    `base_sha`).
    /// 3. Resolve/create the conversation (title = task title, chat type,
    ///    project/worktree/task ids set) with the task prompt persisted as
    ///    the user message, and link it.
    /// 4. Build the root-bound registry (`build_tool_registry_for_root`)
    ///    wrapped in the preset-scoped [`ScopedExecutor`], then run one
    ///    engine turn (harness-shaped: task prompt, worktree root) on the
    ///    conversation's `TurnRuntime`. A timer task fires
    ///    `TurnRuntime::cancel` after the wallclock budget; the engine's
    ///    per-iteration cancel poll stops the turn.
    /// 5. Status: `Running` at start → `AwaitingReview` on success,
    ///    `Failed` on error/timeout. Appended messages persist via the
    ///    origin-scoped `upsert_message` indices (S1b pattern). A toast
    ///    announces the outcome. No UI is built here (S3 owns that).
    pub async fn run_dispatch_inner(&self, task_id: &str, unattended: bool) -> Result<(), String> {
        let task = self
            .conversations_db
            .get_work_task(task_id)
            .map_err(|e| format!("Couldn't load dispatch {task_id}: {e}"))?
            .ok_or_else(|| format!("Dispatch {task_id} wasn't found. It may have been deleted."))?;

        // From here on, failures should land the task in `Failed`.
        let fail_early = |msg: String| -> String {
            let _ = self
                .conversations_db
                .update_work_task_status(task_id, WorkTaskStatus::Failed);
            msg
        };

        let preset =
            Self::dispatch_preset_for(task.safety_preset.as_deref(), self.settings.safety_preset());
        let project = self
            .conversations_db
            .get_project(&task.project_id)
            .map_err(|e| fail_early(format!("Couldn't load this dispatch's project: {e}")))?
            .ok_or_else(|| {
                fail_early(format!(
                    "Project '{}' wasn't found, so there's nowhere to run this dispatch.",
                    task.project_id
                ))
            })?;

        // --- Resolve worktree (existing link, or create + persist + link) ---
        let store = &self.conversations_db;
        let (worktree_path, worktree_id, base_sha) = match task.worktree_id.as_deref() {
            Some(wt_id) => {
                let row = store
                    .list_worktrees(&task.project_id)
                    .map_err(|e| fail_early(format!("Couldn't load the dispatch worktree: {e}")))?
                    .into_iter()
                    .find(|w| w.id == wt_id)
                    .ok_or_else(|| {
                        fail_early(
                            "This dispatch's worktree record is missing. \
                             Create a new dispatch to run it again."
                                .to_string(),
                        )
                    })?;
                (
                    PathBuf::from(&row.path),
                    row.id.clone(),
                    task.base_sha.clone(),
                )
            }
            None => {
                let project_root = PathBuf::from(&project.root_path);
                let repo_root = git::top_level(&project_root).map_err(|e| {
                    fail_early(format!(
                        "This project folder isn't inside a git repository, so Gestu \
                         can't create an isolated worktree for the dispatch: {e}"
                    ))
                })?;
                let wt_path = Self::dispatch_worktree_path(&project_root, task_id);
                let branch = Self::dispatch_branch_name(task_id);
                let created = git::create_worktree(&repo_root, &wt_path, &branch, Some("HEAD"))
                    .map_err(|e| {
                        fail_early(format!(
                            "Couldn't create the dispatch worktree at {}: {e}",
                            wt_path.display()
                        ))
                    })?;
                let now = Utc::now().timestamp_millis();
                let row = Worktree {
                    id: Uuid::new_v4().to_string(),
                    project_id: task.project_id.clone(),
                    path: created.path.to_string_lossy().into_owned(),
                    branch: created.branch.clone(),
                    base_ref: Some("HEAD".to_string()),
                    status: WorktreeStatus::Active,
                    created_at: now,
                };
                store.create_worktree(&row).map_err(|e| {
                    fail_early(format!("Couldn't save the dispatch worktree record: {e}"))
                })?;
                store
                    .update_work_task_links(
                        task_id,
                        task.conversation_id.as_deref(),
                        Some(&row.id),
                        task.pr_url.as_deref(),
                        task.pr_number,
                        Some(&created.head_sha),
                    )
                    .map_err(|e| {
                        fail_early(format!("Couldn't link the worktree to this dispatch: {e}"))
                    })?;
                (created.path, row.id, Some(created.head_sha))
            }
        };
        let _ = &base_sha; // persisted via link above / pre-existing task row

        // --- Resolve conversation (existing, or create + persist prompt) ---
        let now = Utc::now().timestamp_millis();
        let existing_conv = task.conversation_id.as_deref().and_then(|cid| {
            store
                .get_conversation(cid)
                .ok()
                .flatten()
                .map(|conv| (cid.to_string(), conv))
        });
        let (conv_id, mut history) = match existing_conv {
            Some((cid, conv)) => {
                let history: Vec<ChatMessage> =
                    conv.messages.iter().map(|m| m.to_chat_message()).collect();
                (cid, history)
            }
            _ => {
                let mut conv =
                    Conversation::new(Uuid::new_v4().to_string(), task.title.clone(), now);
                conv.project_id = Some(task.project_id.clone());
                conv.worktree_id = Some(worktree_id.clone());
                conv.work_task_id = Some(task.id.clone());
                store.upsert_conversation(&conv).map_err(|e| {
                    fail_early(format!("Couldn't save the dispatch conversation: {e}"))
                })?;
                store
                    .update_work_task_links(
                        task_id,
                        Some(&conv.id),
                        Some(&worktree_id),
                        task.pr_url.as_deref(),
                        task.pr_number,
                        base_sha.as_deref(),
                    )
                    .map_err(|e| {
                        fail_early(format!(
                            "Couldn't link the conversation to this dispatch: {e}"
                        ))
                    })?;
                (conv.id, Vec::new())
            }
        };
        let user_msg = ChatMessage {
            id: Uuid::new_v4().to_string(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text(task.prompt.clone())],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: now,
            stat: None,
            created_files: Vec::new(),
        };
        let origin_base_len = history.len();
        if let Err(e) =
            store.upsert_message(&conv_id, origin_base_len as i64, &user_msg.to_persisted())
        {
            self.report_db_error("save dispatch prompt message", &e);
        }
        history.push(user_msg);

        // --- Registry + preset scope -------------------------------------------
        let mut ctx = tool_context_for_root(
            &self.registry.context,
            worktree_path.clone(),
            Some(conv_id.clone()),
        );
        ctx.unattended = unattended;
        let registry = self.registry.with_context(ctx);
        let scope = DispatchScope {
            preset,
            root: worktree_path.clone(),
            max_wallclock_s: Self::DISPATCH_MAX_WALLCLOCK_S,
            unattended,
            depth: 0,
            allow_shell: false,
            allow_browser: false,
        };
        let scoped = ScopedExecutor::new(registry, scope);

        // --- One harness-shaped turn on this conversation's runtime ------------
        let mut candidates = self.build_candidates();
        // A task may pin a model instance (phone PM jobs pin the local one);
        // promote it ahead of the active-instance order when present.
        if let Some(pinned) = task.model_instance_id.as_deref() {
            if let Some(pos) = candidates.iter().position(|c| c.instance_id == pinned) {
                let chosen = candidates.remove(pos);
                candidates.insert(0, chosen);
            }
        }
        if candidates.is_empty() {
            return Err(fail_early(
                "No AI provider is configured, so the dispatch can't run. \
                 Open Settings → Services or Local AI to add one."
                    .to_string(),
            ));
        }
        let turn_rt = self.runtime_for(&conv_id);
        if turn_rt.begin() {
            return Err(fail_early(
                "This dispatch conversation is already running a turn.".to_string(),
            ));
        }
        turn_rt.reset_for_turn();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        turn_rt.set_cancel(cancel_tx);

        if let Err(e) = store.update_work_task_status(task_id, WorkTaskStatus::Running) {
            self.report_db_error("mark dispatch running", &e);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);

        // Wallclock budget: timer fires the runtime cancel; the engine's
        // per-iteration cancel poll (existing machinery) stops the turn.
        let timed_out = Arc::new(AtomicBool::new(false));
        let timer = if scoped.scope().max_wallclock_s > 0 {
            let timed_out_t = Arc::clone(&timed_out);
            let rt_t = Arc::clone(&turn_rt);
            let budget = Duration::from_secs(scoped.scope().max_wallclock_s);
            Some(self.runtime.spawn(async move {
                tokio::time::sleep(budget).await;
                timed_out_t.store(true, Ordering::SeqCst);
                rt_t.cancel();
            }))
        } else {
            None
        };

        let mut sys_prompt = scoped.scope().with_catalog(|| {
            self.build_system_prompt_with_context(
                &candidates[0],
                false,
                Some(&worktree_path),
                Some(&task.prompt),
            )
        });
        sys_prompt.push_str("\n\n## Gestu Dispatch (isolated task run)\n");
        sys_prompt.push_str(&format!(
            "- Workspace (worktree) directory: {}\n\
             - Safety preset: {} — {}\n\
             - File tools are confined to the workspace directory above. \
               Finish with a summary of what you changed; a human will review it.\n",
            worktree_path.display(),
            preset.id(),
            preset.layman_summary(),
        ));

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<TurnEvent>();
        let rt_ev = Arc::clone(&turn_rt);
        let db_ev = Arc::clone(&self.conversations_db);
        let conv_id_ev = conv_id.clone();
        let saw_failure = Arc::new(AtomicBool::new(false));
        let saw_failure_fwd = Arc::clone(&saw_failure);
        let fwd = tokio::spawn(async move {
            let mut turn_appended: usize = 0;
            while let Some(ev) = ev_rx.recv().await {
                match ev {
                    TurnEvent::Status(s) => rt_ev.set_status(s),
                    TurnEvent::TextDelta(t) => rt_ev.append_text(&t),
                    TurnEvent::ReasoningDelta(r) => rt_ev.append_reasoning(&r),
                    TurnEvent::ToolCallStarted { name, .. } => {
                        rt_ev.set_status(format!("Running {name}..."));
                    }
                    TurnEvent::MessageAppended(msg) => {
                        rt_ev.note_public_message(&msg);
                        rt_ev.clear_stream_deltas();
                        // S1b origin-scoped indices: always persist to the
                        // ORIGIN conversation at its own index. The visible
                        // `chat_messages` list is NOT appended mid-turn
                        // (v0: under `&self` the plain-field lock can't move
                        // into this 'static forwarder; the end-of-turn
                        // `saved_conversations` refresh surfaces the
                        // conversation, and opening it reloads messages).
                        let idx = (origin_base_len + 1 + turn_appended) as i64;
                        turn_appended += 1;
                        if let Err(e) = db_ev.upsert_message(&conv_id_ev, idx, &msg.to_persisted())
                        {
                            tracing::warn!(what = "save dispatch message", error = %e, "conversation store error");
                        }
                    }
                    TurnEvent::Failed(err_msg) => {
                        saw_failure_fwd.store(true, Ordering::SeqCst);
                        let err_note = ChatMessage {
                            id: Uuid::new_v4().to_string(),
                            role: ChatRole::Assistant,
                            parts: vec![MessagePart::Text(format!("Error: {err_msg}"))],
                            attachments: Vec::new(),
                            ui_submission: None,
                            pending: false,
                            fallback_service_name: None,
                            status_note: true,
                            responses_id: None,
                            timestamp_epoch_ms: Utc::now().timestamp_millis(),
                            stat: None,
                            created_files: Vec::new(),
                        };
                        // Origin-scoped index (see MessageAppended arm).
                        let idx = (origin_base_len + 1 + turn_appended) as i64;
                        turn_appended += 1;
                        if let Err(e) =
                            db_ev.upsert_message(&conv_id_ev, idx, &err_note.to_persisted())
                        {
                            tracing::warn!(what = "save dispatch error note", error = %e, "conversation store error");
                        }
                    }
                    _ => {}
                }
            }
        });

        let turn_hooks = gestu_tools::hooks::WorkspaceTurnHooks::new(
            worktree_path.clone(),
            self.data_dir.clone(),
            !matches!(preset, gestu_storage::models::SafetyPreset::Safe),
            self.settings.total_privacy_mode(),
        );
        let turn_opts = TurnOptions {
            total_privacy: Some(self.settings.total_privacy_mode()),
            dry_run: Some(self.settings.dry_run_mode()),
            steering_queue: Some(turn_rt.steering_queue.as_ref()),
            hooks: Some(&turn_hooks),
            wire_tap_agent: Some("main/dispatch".to_string()),
            ..Default::default()
        };
        let turn_res = self
            .engine
            .run_turn_with_options(
                TurnParams {
                    candidates,
                    history,
                    system_prompt: Some(sys_prompt),
                    request_timeout: Some(Duration::from_secs(180)),
                    allow_tools: true,
                },
                Some(&scoped),
                Some(&ev_tx),
                Some(&cancel_rx),
                turn_opts,
            )
            .await;
        drop(ev_tx);
        let _ = fwd.await;
        if let Some(timer) = timer {
            timer.abort();
        }
        turn_rt.finish_turn();

        // --- Settle status --------------------------------------------------------
        let outcome: Result<(), String> = if timed_out.load(Ordering::SeqCst) {
            Err(format!(
                "The dispatch ran out of time ({} minutes) and was stopped. \
                 Its partial work is saved in the worktree for review.",
                Self::DISPATCH_MAX_WALLCLOCK_S / 60
            ))
        } else if saw_failure.load(Ordering::SeqCst) {
            Err(
                "The dispatch turn reported a failure. See the conversation for details."
                    .to_string(),
            )
        } else {
            match turn_res {
                Ok(_) => Ok(()),
                Err(LlmError::QuotaExceeded {
                    is_free_tier,
                    resets_at,
                    message,
                    ..
                }) => {
                    *write_recover(&self.quota_lockout) = Some(QuotaLockoutInfo {
                        is_free_tier,
                        resets_at,
                        message: message.clone(),
                    });
                    Err(format!(
                        "The dispatch stopped: provider quota exceeded — {message}"
                    ))
                }
                Err(err) => Err(format!("The dispatch failed: {err}")),
            }
        };

        let status = if outcome.is_ok() {
            WorkTaskStatus::AwaitingReview
        } else {
            WorkTaskStatus::Failed
        };
        if let Err(e) = store.update_work_task_status(task_id, status) {
            self.report_db_error("settle dispatch status", &e);
        }
        match store.list_conversations() {
            Ok(list) => {
                *write_recover(&self.saved_conversations) = Arc::new(list);
            }
            Err(e) => {
                self.report_db_error("reload conversation list after dispatch", &e);
            }
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);

        match &outcome {
            Ok(()) => {
                show_windows_toast_if_unfocused(
                    "Gestu dispatch finished",
                    &format!("“{}” is ready for your review.", task.title),
                );
                Ok(())
            }
            Err(msg) => {
                show_windows_toast_if_unfocused(
                    "Gestu dispatch failed",
                    &format!("{} stopped: see the conversation for details.", task.title),
                );
                Err(msg.clone())
            }
        }
    }

    pub fn sync_mcp_servers(&self) {
        let mcp_manager = self.mcp_manager.clone();
        let registry = self.registry.clone();
        let mcp_statuses = self.mcp_statuses.clone();
        let ui_tx = self.ui_tx.clone();
        self.runtime.spawn(async move {
            mcp_manager.sync_all(&registry).await;
            let st = mcp_manager.status_snapshot().await;
            *write_recover(&mcp_statuses) = st;
            let _ = ui_tx.send(UiNotification::Refresh);
        });
    }

    pub fn popular_mcp_list(&self) -> Vec<PopularMcpServer> {
        popular_mcp_servers()
    }

    pub fn all_provider_defs(&self) -> Vec<ServiceDef> {
        all_services()
    }

    pub fn add_mcp_server(&self, cfg: McpServerConfig, sync_after: Arc<Self>) {
        if self.is_feature_locked(gestu_llm::pro::ProFeature::McpServers) {
            self.notify_feature_locked(gestu_llm::pro::ProFeature::McpServers);
            return;
        }
        let mut servers = self.settings.mcp_servers();
        servers.push(cfg);
        self.settings.set_mcp_servers(&servers);
        sync_after.sync_mcp_servers();
    }

    pub fn remove_mcp_server(&self, id: &str, sync_after: Arc<Self>) {
        let mut servers = self.settings.mcp_servers();
        servers.retain(|s| s.id != id);
        self.settings.set_mcp_servers(&servers);
        sync_after.sync_mcp_servers();
    }

    pub fn import_claude_mcp(&self, sync_after: Arc<Self>) -> usize {
        if self.is_feature_locked(gestu_llm::pro::ProFeature::McpServers) {
            self.notify_feature_locked(gestu_llm::pro::ProFeature::McpServers);
            return 0;
        }
        let imp = import_claude_desktop_config(None);
        if imp.servers.is_empty() {
            return 0;
        }
        let mut existing = self.settings.mcp_servers();
        let added = imp.servers.len();
        existing.extend(imp.servers);
        self.settings.set_mcp_servers(&existing);
        sync_after.sync_mcp_servers();
        added
    }

    pub fn add_shared_folder(&self, path: String) {
        let mut list = self.settings.shared_folders();
        if !list.iter().any(|f| f.path.eq_ignore_ascii_case(&path)) {
            list.push(SharedFolderConfig {
                path,
                read_only: false,
            });
            self.settings.set_shared_folders(&list);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn remove_shared_folder(&self, idx: usize) {
        let mut list = self.settings.shared_folders();
        if idx < list.len() {
            list.remove(idx);
            self.settings.set_shared_folders(&list);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn is_auto_start_enabled(&self) -> bool {
        is_start_with_windows()
    }

    pub fn toggle_auto_start(&self, enabled: bool) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        set_start_with_windows(enabled, &exe)?;
        self.settings.set_daemon_enabled(enabled);
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(())
    }

    /// S44: block on this controller's runtime from any thread. On a
    /// runtime thread, `block_in_place` first (multi-thread runtime)
    /// instead of panicking with "Cannot start a runtime from within
    /// a runtime" — the bridge/shutdown callers are not always on
    /// plain OS threads.
    pub(crate) fn block_on_runtime<F: std::future::Future>(&self, fut: F) -> F::Output {
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(|| self.runtime.block_on(fut))
        } else {
            self.runtime.block_on(fut)
        }
    }

    /// Releases the single-instance lock early so an elevated replacement process can cleanly
    /// assume ownership during "Restart as Administrator" handover.
    pub fn release_single_instance_for_handover(&self) {
        self._single_instance.release_for_handover();
    }

    pub fn shutdown(&self) {
        if let Some(tray) = &self._tray {
            tray.shutdown();
        }
        self.flush_pending_geometry();
        gestu_tools::subagent::SubagentManager::global().kill_all_running(&self.data_dir);
        self.tts.stop();
        self.stt.stop();
        let llama = self.local_llama.clone();
        self.block_on_runtime(async move {
            let _ = tokio::time::timeout(Duration::from_secs(3), llama.shutdown()).await;
        });
        let _ = self.shutdown_tx.send(true);
        if let Some(srv) = &self.debug_server {
            srv.shutdown();
        }
        self._single_instance.release_for_handover();
    }
}

struct ControllerDebugBridge {
    target: Arc<RwLock<Option<std::sync::Weak<AppController>>>>,
}

impl ControllerDebugBridge {
    fn with_ctrl<F, R>(&self, f: F) -> Option<R>
    where
        F: FnOnce(&Arc<AppController>) -> R,
    {
        let weak = self.target.read().ok()?.clone()?;
        let arc = weak.upgrade()?;
        Some(f(&arc))
    }
}

impl DebugBridge for ControllerDebugBridge {
    fn snapshot_state(&self) -> Value {
        self.with_ctrl(|c| {
            let (pname, model) = c.active_provider_label();
            json!({
                "ok": true,
                "activeRoute": read_recover(&c.active_route).as_str(),
                "currentConversationId": *read_recover(&c.current_conversation_id),
                "isTurnRunning": c.is_streaming.load(Ordering::SeqCst),
                "chatHistoryCount": read_recover(&c.chat_messages).len(),
                "savedConversationsCount": read_recover(&c.saved_conversations).len(),
                "activeService": pname,
                "activeModel": model,
                "themeMode": c.settings.theme_mode().as_name(),
                "canvasBackground": c.settings.canvas_background().as_name(),
                "totalPrivacyMode": c.settings.total_privacy_mode(),
                "dryRunMode": c.settings.dry_run_mode(),
                "availableToolsCount": c.registry.builtin_ids().len(),
                "voiceMode": c.voice_mode(),
                "voicePhase": format!("{:?}", c.voice_phase()),
            })
        })
        .unwrap_or_else(|| json!({ "ok": false }))
    }

    fn active_route(&self) -> String {
        self.with_ctrl(|c| read_recover(&c.active_route).as_str().to_string())
            .unwrap_or_else(|| "chat".into())
    }

    fn navigate(&self, route: &str) -> Result<(), String> {
        let parsed = AppRoute::from_str(route).ok_or_else(|| {
            format!("Unknown route: '{route}' (expected chat|today|studio|harness|activity|stats|settings)")
        })?;
        self.with_ctrl(|c| {
            *write_recover(&c.active_route) = parsed;
            let _ = c.ui_tx.send(UiNotification::Navigate(parsed));
        });
        Ok(())
    }

    fn set_theme(&self, theme_name: &str) -> Result<(), String> {
        let mode = ThemeMode::from_name(theme_name);
        if mode.as_name() != theme_name.trim() {
            return Err(format!("Unknown theme: '{theme_name}'"));
        }
        self.with_ctrl(|c| {
            c.settings.set_theme_mode(mode);
            let _ = c.ui_tx.send(UiNotification::ThemeChanged);
        });
        Ok(())
    }

    fn list_conversations(&self) -> Value {
        self.with_ctrl(|c| {
            let list: Vec<Value> = read_recover(&c.saved_conversations)
                .iter()
                .map(|conv| {
                    json!({
                        "id": conv.id,
                        "title": conv.title,
                        "messageCount": conv.messages.len(),
                        "updatedAt": conv.updated_at,
                    })
                })
                .collect();
            Value::Array(list)
        })
        .unwrap_or_else(|| json!([]))
    }

    fn invoke_tool(&self, name: &str, args: Value) -> Value {
        self.with_ctrl(|c| {
            let reg = c.registry.clone();
            let tool_name = name.to_string();
            let out = c.block_on_runtime(async move { reg.invoke_by_name(&tool_name, args).await });
            json!({
                "ok": out.succeeded,
                "tool": out.tool_name,
                "durationMs": out.duration_ms,
                "content": out.content,
            })
        })
        .unwrap_or_else(|| json!({ "ok": false, "error": "Controller unavailable" }))
    }

    fn request_quit(&self) {
        let _ = self.with_ctrl(|c| {
            let _ = c.ui_tx.send(UiNotification::Quit);
        });
    }

    fn ui_action(&self, action: &str, args: Value) -> Value {
        self.with_ctrl(|c| crate::model_picker::debug_ui_action(c, action, &args))
            .unwrap_or_else(|| json!({ "ok": false, "error": "Controller unavailable" }))
    }

    // --- S8 agent-CLI surface -------------------------------------------
    fn projects(&self) -> Value {
        self.with_ctrl(|c| {
            Value::Array(
                c.projects_snapshot()
                    .iter()
                    .map(|p| json!({ "id": p.id, "name": p.name, "root_path": strip_verbatim_prefix(&p.root_path) }))
                    .collect(),
            )
        })
        .unwrap_or_else(|| json!([]))
    }

    fn tasks(&self, project_id: &str) -> Value {
        self.with_ctrl(|c| {
            Value::Array(
                c.project_tasks_snapshot(project_id)
                    .iter()
                    .map(|t| {
                        json!({
                            "id": t.id,
                            "title": t.title,
                            "status": serde_json::to_value(&t.status)
                                .ok()
                                .and_then(|v| v.as_str().map(|s| s.to_string()))
                                .unwrap_or_default(),
                            "safety_preset": t.safety_preset,
                            "conversation_id": t.conversation_id,
                        })
                    })
                    .collect(),
            )
        })
        .unwrap_or_else(|| json!([]))
    }

    fn needs_you(&self) -> Value {
        self.with_ctrl(|c| needs_you_value(c))
            .unwrap_or_else(|| json!({ "ok": false, "error": "Controller unavailable" }))
    }

    fn start_dispatch(
        &self,
        project_id: &str,
        title: &str,
        prompt: &str,
        preset: Option<String>,
    ) -> Result<String, String> {
        let preset = match preset.as_deref() {
            None => None,
            Some(raw) => Some(parse_preset_arg(raw)?),
        };
        let title = if title.trim().is_empty() {
            // Reuse the Projects screen's derivation (first non-empty line,
            // whitespace collapsed, capped at 80 chars + "…").
            let derived = crate::ui::projects::title_from_prompt(prompt);
            if derived.is_empty() {
                "Dispatch".to_string()
            } else {
                derived
            }
        } else {
            title.to_string()
        };
        match self.with_ctrl(|c| c.start_dispatch(project_id, &title, prompt, preset)) {
            Some(Ok(id)) => Ok(id),
            Some(Err(e)) => Err(e),
            None => Err("Controller unavailable".into()),
        }
    }

    fn approve(&self, gate: &str, id: u64, approved: bool) -> Result<bool, String> {
        let ctrl = self
            .with_ctrl(|c| c.clone())
            .ok_or_else(|| "Controller unavailable".to_string())?;
        approve_on_ctrl(&ctrl, gate, id, approved)
    }

    fn approve_edited(
        &self,
        gate: &str,
        id: u64,
        title: &str,
        steps: Vec<String>,
    ) -> Result<bool, String> {
        if gate != "plan" {
            return Err("Only plan approvals can be edited.".to_string());
        }
        let ctrl = self
            .with_ctrl(|c| c.clone())
            .ok_or_else(|| "Controller unavailable".to_string())?;
        let title = if title.trim().is_empty() {
            ctrl.gates
                .plan
                .pending_requests()
                .iter()
                .find(|r| r.id == id)
                .map(|r| r.title.clone())
                .unwrap_or_default()
        } else {
            title.to_string()
        };
        Ok(ctrl.gates.plan.resolve_edited(id, title, steps))
    }

    fn relay_pair_start(&self) -> Result<String, String> {
        let ctrl = self
            .with_ctrl(|c| c.clone())
            .ok_or_else(|| "Controller unavailable".to_string())?;
        ctrl.block_on_runtime(ctrl.start_relay_pairing())
    }

    fn browser_navigate(&self, url: &str) -> bool {
        // Open or focus the built-in browser window without self-hiding even if
        // Projects' docked Browser toggle is currently closed.
        crate::browser_pane::open_detached(Some(url))
    }

    fn bot_hook_url(&self) -> Option<String> {
        self.with_ctrl(|c| {
            let alias = c
                .settings
                .relay_bot_alias()
                .filter(|a| !a.is_empty())
                .unwrap_or_else(|| {
                    let a = uuid::Uuid::new_v4().to_string();
                    c.settings.set_relay_bot_alias(&a);
                    a
                });
            format!("https://api.gestu.ca/relay/bot/hook/{alias}/<BOT_SHARED_SECRET>")
        })
    }
}

/// S16: shared needs-you payload (debug bridge + relay poller).
pub fn needs_you_value(ctrl: &AppController) -> Value {
    // S54: plan entries carry title + steps so phone/desktop editors can
    // prefill the real plan (additive fields; older clients ignore them).
    let plan_by_id: std::collections::HashMap<u64, gestu_tools::gates::PlanApprovalRequest> = ctrl
        .gates
        .plan
        .pending_requests()
        .into_iter()
        .map(|r| (r.id, r))
        .collect();
    json!({
        "approvals": ctrl.pending_approvals_count(),
        "awaiting_review": ctrl.awaiting_review_count(),
        "pending": ctrl
            .gates
            .pending_queue()
            .iter()
            .map(|e| {
                let mut v = json!({ "gate": e.kind, "id": e.id, "summary": e.summary });
                if e.kind == "plan" {
                    if let Some(req) = plan_by_id.get(&e.id) {
                        v["title"] = json!(req.title);
                        v["steps"] = json!(req.steps);
                    }
                }
                v
            })
            .collect::<Vec<_>>(),
    })
}

/// Title of the dedicated phone Project Manager conversation. The
/// relay PM chat finds-or-creates exactly this thread so phone
/// messages land in one durable conversation (also visible in the
/// desktop chat list) instead of hijacking the active desktop chat.
pub const PM_CHAT_CONVERSATION_TITLE: &str = "Phone Project Manager";

/// Char-safe preview cap for relay payloads (phone list rows).
fn pm_preview(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// The local (on-device) candidate instance to pin PM work to, when
/// one is configured and enabled. `None` = no local instance; callers
/// keep the active-instance-first order.
pub fn pm_local_instance_id(ctrl: &AppController) -> Option<String> {
    ctrl.build_candidates()
        .into_iter()
        .find(|c| c.service.is_on_device)
        .map(|c| c.instance_id)
}

fn pm_candidate_value(c: &ProviderCandidate) -> Value {
    json!({
        "instance_id": c.instance_id,
        "name": c.fallback_display_name
            .clone()
            .unwrap_or_else(|| c.service.display_name.to_string()),
        "model_id": c.credentials.model_id,
        "local": c.service.is_on_device,
    })
}

/// Phone PM snapshot: every project with its jobs, plus the model
/// line-up (active first, local flagged). Degrades to empty lists on
/// store errors so a phone refresh never hard-fails on one bad row.
pub fn pm_snapshot_value(ctrl: &AppController) -> Value {
    let candidates = ctrl.build_candidates();
    let projects = ctrl
        .conversations_db
        .list_projects(false)
        .unwrap_or_default();
    // Finalized decisions (Done/Cancelled/Failed) travel separately:
    // the phone keeps them out of the active Jobs list and shows them
    // in its Activity window instead.
    let mut finalized: Vec<(i64, Value)> = projects
        .iter()
        .flat_map(|p| {
            ctrl.conversations_db
                .list_work_tasks(&p.id, None)
                .unwrap_or_default()
                .into_iter()
                .filter(|t| {
                    // Failed stays in the PM list (it still needs a
                    // retry override); only user-finalized decisions
                    // (kept/discarded/cancelled) move to Activity.
                    matches!(t.status, WorkTaskStatus::Done | WorkTaskStatus::Cancelled)
                })
                .map(move |t| {
                    (
                        t.updated_at,
                        json!({
                            "id": t.id,
                            "title": t.title,
                            "status": t.status.as_name(),
                            "project_name": p.name.clone(),
                            "preset": t.safety_preset,
                            "result_preview": pm_task_result_preview(ctrl, &t),
                            "created_at": t.created_at,
                            "updated_at": t.updated_at,
                        }),
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect();
    finalized.sort_by(|a, b| b.0.cmp(&a.0));
    let finalized: Vec<Value> = finalized.into_iter().take(20).map(|(_, v)| v).collect();
    // Conversations the phone PM can pick from: every live desktop chat,
    // newest first, so a phone command can continue an existing thread
    // instead of always landing in the dedicated PM conversation.
    let mut conversations: Vec<(i64, Value)> = ctrl
        .conversations_db
        .list_conversations()
        .unwrap_or_default()
        .into_iter()
        .filter(|c| !c.archived)
        .map(|c| {
            (
                c.updated_at,
                json!({
                    "id": c.id,
                    "title": if c.title.trim().is_empty() {
                        "Untitled chat"
                    } else {
                        c.title.as_str()
                    },
                    "updated_at": c.updated_at,
                    "message_count": c.messages.len(),
                }),
            )
        })
        .collect();
    conversations.sort_by(|a, b| b.0.cmp(&a.0));
    let conversations: Vec<Value> = conversations.into_iter().take(30).map(|(_, v)| v).collect();
    json!({
        "turbo": ctrl.is_full_access_effective(),
        "safety_preset": ctrl.settings.safety_preset().id(),
        "active_model": candidates.first().map(pm_candidate_value),
        "local_model_id": pm_local_instance_id(ctrl),
        "models": candidates.iter().map(pm_candidate_value).collect::<Vec<_>>(),
        "projects": projects
            .iter()
            .map(|p| {
                let tasks = ctrl
                    .conversations_db
                    .list_work_tasks(&p.id, None)
                    .unwrap_or_default();
                json!({
                    "id": p.id,
                    "name": p.name,
                    "root_path": p.root_path,
                    "tasks": tasks
                        .iter()
                        .map(|t| {
                            let mut row = pm_task_header(t);
                            row["result_preview"] = json!(pm_task_result_preview(ctrl, t));
                            row
                        })
                        .collect::<Vec<_>>(),
                })
            })
            .collect::<Vec<_>>(),
        "finalized": finalized,
        "conversations": conversations,
    })
}

/// The lightweight part of a phone job. Approval polls need no chat lookup
/// until the task actually changes.
pub(crate) fn pm_task_header(t: &WorkTask) -> Value {
    json!({
        "id": t.id,
        "title": t.title,
        "status": t.status.as_name(),
        "prompt_preview": pm_preview(&t.prompt, 160),
        "prompt": pm_preview(&t.prompt, 2000),
        "preset": t.safety_preset,
        "created_at": t.created_at,
        "updated_at": t.updated_at,
    })
}

/// A job's latest assistant text (its result summary — or the
/// roadblock it stopped at, e.g. "no write tool under the Safe
/// preset") from its linked dispatch conversation. `None` when the
/// job has no conversation or no assistant text yet.
pub fn pm_task_result_preview(ctrl: &AppController, task: &WorkTask) -> Option<String> {
    let conv_id = task.conversation_id.as_deref()?;
    let conv = ctrl.conversations_db.get_conversation(conv_id).ok()??;
    let last_text = conv
        .messages
        .iter()
        .map(|m| m.to_chat_message())
        .filter(|m| m.role == ChatRole::Assistant)
        .filter_map(|m| {
            let text: Vec<&str> = m
                .parts
                .iter()
                .filter_map(|p| match p {
                    MessagePart::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect();
            let text = text.join(" ");
            (!text.trim().is_empty()).then_some(text)
        })
        .next_back()?;
    Some(pm_preview(&last_text, 500))
}

/// Start a dispatch from the phone PM composer: same validation and
/// spawn path as the desktop Projects form, pinned to the local
/// model instance when one exists. Returns the task ID and whether this delivery created it.
pub fn start_pm_task(
    ctrl: &Arc<AppController>,
    project_id: &str,
    title: &str,
    prompt: &str,
    preset: Option<SafetyPreset>,
    delivery: Option<(&str, &str)>,
) -> Result<(String, bool), String> {
    let prompt = validate_dispatch_prompt(prompt)?;
    match ctrl.conversations_db.get_project(project_id) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return Err(
                "That project couldn't be found. Pick a project and try again.".to_string(),
            );
        }
        Err(e) => {
            return Err(format!(
                "Couldn't load your projects. Please try again. ({e})"
            ));
        }
    }
    let mut task = build_dispatch_work_task(project_id, title, prompt, preset);
    task.model_instance_id = pm_local_instance_id(ctrl);
    let task_id = task.id.clone();
    let previous = match delivery {
        Some((device, message)) => ctrl
            .conversations_db
            .create_relay_task(device, message, &task),
        None => ctrl.conversations_db.create_work_task(&task).map(|_| None),
    }
    .map_err(|e| format!("Couldn't save this job. Please try again. ({e})"))?;
    if let Some(existing) = previous {
        let prior = ctrl
            .conversations_db
            .get_work_task(&existing)
            .map_err(|e| e.to_string())?;
        if prior.is_none_or(|job| job.project_id != project_id) {
            return Err("This request was already handled. Refresh your projects.".into());
        }
        return Ok((existing, false));
    }
    ctrl.spawn_dispatch_run(&task_id);
    let _ = ctrl.ui_tx.send(UiNotification::Refresh);
    Ok((task_id, true))
}

/// Re-run a phone PM job with an explicit preset override (the
/// roadblock escape hatch: a Safe-preset job that stopped with "no
/// write tool" retries under Standard/Full and can actually write).
/// Returns the retry ID and whether it was created. The original is untouched.
pub fn pm_retry_task(
    ctrl: &Arc<AppController>,
    task_id: &str,
    preset: Option<SafetyPreset>,
    delivery: Option<(&str, &str)>,
) -> Result<(String, bool), String> {
    let task = ctrl
        .conversations_db
        .get_work_task(task_id)
        .map_err(|e| format!("Couldn't load that job. Please try again. ({e})"))?
        .ok_or_else(|| "That job couldn't be found.".to_string())?;
    let preset = preset.or_else(|| task.safety_preset.as_deref().map(SafetyPreset::from_name));
    start_pm_task(
        ctrl,
        &task.project_id,
        &task.title,
        &task.prompt,
        preset,
        delivery,
    )
}

/// Phone PM job actions: cancel a running job, keep its worktree
/// changes (ff-merge into the original folder), or discard them
/// (restore the worktree). Keep/discard are async on the controller
/// runtime (fire-and-forget with a warn log); the phone re-reads the
/// snapshot to see the settled status.
pub fn pm_task_action(
    ctrl: &Arc<AppController>,
    task_id: &str,
    action: &str,
) -> Result<(), String> {
    let title = ctrl
        .conversations_db
        .get_work_task(task_id)
        .ok()
        .flatten()
        .map(|t| t.title)
        .unwrap_or_default();
    match action {
        "cancel" => {
            if ctrl.cancel_dispatch(task_id) {
                record_phone_pm_event(&ctrl, format!("[Phone] Cancelled job '{title}'."));
                Ok(())
            } else {
                Err("That job couldn't be found.".to_string())
            }
        }
        "keep" | "discard" => {
            let this = ctrl.clone();
            let id = task_id.to_string();
            let keep = action == "keep";
            let verb = if keep {
                "Keep changes"
            } else {
                "Discard changes"
            };
            record_phone_pm_event(ctrl, format!("[Phone] {verb} requested for job '{title}'."));
            ctrl.runtime.spawn(async move {
                let res = if keep {
                    this.keep_changes(&id).await
                } else {
                    this.undo_worktree_changes(&id).await
                };
                match res {
                    Ok(()) => {
                        record_phone_pm_event(
                            &this,
                            format!(
                                "[Phone] {} done for job '{}'.",
                                if keep { "Keep changes" } else { "Discard changes" },
                                title
                            ),
                        );
                    }
                    Err(e) => {
                        tracing::warn!(task_id = %id, action = %if keep { "keep" } else { "discard" }, error = %e, "phone PM job action failed");
                        record_phone_pm_event(
                            &this,
                            format!(
                                "[Phone] {} failed for job '{}': {e}",
                                if keep { "Keep changes" } else { "Discard changes" },
                                title
                            ),
                        );
                    }
                }
            });
            Ok(())
        }
        other => Err(format!("Unknown job action '{other}'.")),
    }
}

/// Unified Full Access (Turbo) toggle: sets the desktop Full Access bool, the
/// safety preset, AND the Harness sandbox mode together so Chat, Harness,
/// Settings, and Phone always reflect the exact same setting.
/// Returns the settled Full Access state.
pub fn set_pm_turbo(ctrl: &AppController, enabled: bool) -> bool {
    if enabled && ctrl.is_feature_locked(gestu_llm::pro::ProFeature::FullAccessMode) {
        ctrl.notify_feature_locked(gestu_llm::pro::ProFeature::FullAccessMode);
        return false;
    }
    ctrl.settings.set_full_access_mode(enabled);
    ctrl.settings.set_safety_preset(if enabled {
        SafetyPreset::FullAccess
    } else {
        SafetyPreset::Standard
    });
    if enabled {
        ctrl.settings
            .set_harness_sandbox_mode(HarnessSandboxMode::FullAccess);
        ctrl.harness
            .set_sandbox_mode_silent(HarnessSandboxMode::FullAccess);
    } else if ctrl.harness.sandbox_mode() == HarnessSandboxMode::FullAccess {
        ctrl.settings
            .set_harness_sandbox_mode(HarnessSandboxMode::WorkspaceWrite);
        ctrl.harness
            .set_sandbox_mode_silent(HarnessSandboxMode::WorkspaceWrite);
    }
    let _ = ctrl.ui_tx.send(UiNotification::Refresh);
    ctrl.is_full_access_effective()
}

/// Record one phone-originated action in the PM conversation as a
/// status-note message, so the desktop shows the same audit trail
/// the phone acted on (approvals, job starts/retries, keep/discard/
/// cancel outcomes, Turbo flips). Text is `[Phone]`-prefixed because
/// the persisted format does not round-trip the status-note flag.
pub fn record_phone_pm_event(ctrl: &AppController, text: String) {
    let Ok(conv_id) = pm_chat_conversation_id(ctrl) else {
        return;
    };
    let store = &ctrl.conversations_db;
    let count = store
        .get_conversation(&conv_id)
        .ok()
        .flatten()
        .map(|c| c.messages.len())
        .unwrap_or(0);
    let msg = ChatMessage {
        id: Uuid::new_v4().to_string(),
        role: ChatRole::Assistant,
        parts: vec![MessagePart::Text(text)],
        attachments: Vec::new(),
        ui_submission: None,
        pending: false,
        fallback_service_name: None,
        status_note: true,
        responses_id: None,
        timestamp_epoch_ms: Utc::now().timestamp_millis(),
        stat: None,
        created_files: Vec::new(),
    };
    if let Err(e) = store.upsert_message(&conv_id, count as i64, &msg.to_persisted()) {
        ctrl.report_db_error("record phone PM event", &e);
    }
    // If the desktop is looking at this very conversation, reload its
    // messages so the note appears live instead of on next reopen.
    if read_recover(&ctrl.current_conversation_id).as_str() == conv_id.as_str() {
        if let Ok(Some(conv)) = store.get_conversation(&conv_id) {
            *write_recover(&ctrl.chat_messages) =
                Arc::new(conv.messages.iter().map(|m| m.to_chat_message()).collect());
        }
    }
    let _ = ctrl.ui_tx.send(UiNotification::Refresh);
}

/// The existing PM conversation id without creating one. Exact-title match
/// wins (oldest thread — self-heals if a duplicate was ever created), then
/// the persisted id (survives renaming the PM thread itself).
fn pm_existing_conversation_id(ctrl: &AppController) -> Option<String> {
    let store = &ctrl.conversations_db;
    let all = store.list_conversations().unwrap_or_default();
    if let Some(found) = all
        .iter()
        .filter(|c| c.title == PM_CHAT_CONVERSATION_TITLE && !c.archived)
        .min_by_key(|c| c.created_at)
    {
        ctrl.settings.set_pm_conversation_id(&found.id);
        return Some(found.id.clone());
    }
    if let Some(id) = ctrl.settings.pm_conversation_id() {
        if let Ok(Some(conv)) = store.get_conversation(&id) {
            if !conv.archived {
                return Some(id);
            }
        }
    }
    None
}

/// Find-or-create the dedicated phone PM conversation.
fn pm_chat_conversation_id(ctrl: &AppController) -> Result<String, String> {
    let store = &ctrl.conversations_db;
    if let Some(found_id) = pm_existing_conversation_id(ctrl) {
        ctrl.settings.set_pm_conversation_id(&found_id);
        return Ok(found_id);
    }
    let mut conv = Conversation::new(
        Uuid::new_v4().to_string(),
        PM_CHAT_CONVERSATION_TITLE,
        Utc::now().timestamp_millis(),
    );
    conv.pinned = true;
    store
        .upsert_conversation(&conv)
        .map_err(|e| format!("Couldn't create the PM conversation. Please try again. ({e})"))?;
    ctrl.settings.set_pm_conversation_id(&conv.id);
    Ok(conv.id)
}

/// Rename one conversation from the phone picker. Returns the settled title.
pub fn rename_pm_conversation(
    ctrl: &AppController,
    conversation_id: &str,
    title: &str,
) -> Result<String, String> {
    let new_title = title.trim();
    if new_title.is_empty() {
        return Err("Name is empty.".to_string());
    }
    if new_title.chars().count() > 80 {
        return Err("Name is too long.".to_string());
    }
    let store = &ctrl.conversations_db;
    let conv = store
        .get_conversation(conversation_id)
        .ok()
        .flatten()
        .filter(|c| !c.archived)
        .ok_or_else(|| "That conversation couldn't be found.".to_string())?;
    let old_title = conv.title.clone();
    // Record BEFORE applying: the note resolves the PM thread by title/id, and
    // renaming the PM thread itself first would orphan the note's lookup.
    record_phone_pm_event(
        ctrl,
        format!("[Phone] Renamed conversation '{old_title}' to '{new_title}'."),
    );
    store
        .rename_conversation(conversation_id, new_title)
        .map_err(|e| format!("Couldn't rename the conversation. Please try again. ({e})"))?;
    Ok(new_title.to_string())
}

/// Append a phone PM chat message and run its turn on the PM
/// conversation's own runtime, pinned to the local instance when
/// configured. A busy runtime takes the message as steering, exactly
/// like the desktop chat input. The desktop active conversation is
/// never touched.
pub fn send_pm_chat_message(
    ctrl: &Arc<AppController>,
    conversation_id: Option<String>,
    text: String,
) -> Result<(), String> {
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        return Err("Message is empty.".to_string());
    }
    // No explicit conversation -> the dedicated PM thread. An explicit
    // id continues that desktop conversation instead of starting a new
    // one per phone command.
    let store = &ctrl.conversations_db;
    let requested = conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let pm_existing = pm_existing_conversation_id(ctrl);
    let conv_id = match requested {
        Some(id) => match store.get_conversation(id) {
            Ok(Some(conv)) if !conv.archived => id.to_string(),
            _ => return Err("That conversation couldn't be found.".to_string()),
        },
        None => pm_chat_conversation_id(ctrl)?,
    };
    let is_pm_thread = requested.is_none() || pm_existing.as_deref() == Some(conv_id.as_str());
    let turn_rt = ctrl.runtime_for(&conv_id);
    if turn_rt.is_active() {
        turn_rt.steering_queue.enqueue(trimmed);
        turn_rt
            .pending_steering_count
            .fetch_add(1, Ordering::SeqCst);
        let _ = ctrl.ui_tx.send(UiNotification::Refresh);
        return Ok(());
    }
    let store = &ctrl.conversations_db;
    let conv = store
        .get_conversation(&conv_id)
        .map_err(|e| format!("Couldn't load the PM conversation. Please try again. ({e})"))?
        .ok_or_else(|| "The PM conversation couldn't be found.".to_string())?;
    let mut history: Vec<ChatMessage> = conv.messages.iter().map(|m| m.to_chat_message()).collect();
    let user_msg = ChatMessage {
        id: Uuid::new_v4().to_string(),
        role: ChatRole::User,
        parts: vec![MessagePart::Text(trimmed)],
        attachments: Vec::new(),
        ui_submission: None,
        pending: false,
        fallback_service_name: None,
        status_note: false,
        responses_id: None,
        timestamp_epoch_ms: Utc::now().timestamp_millis(),
        stat: None,
        created_files: Vec::new(),
    };
    let idx = history.len() as i64;
    if let Err(e) = store.upsert_message(&conv_id, idx, &user_msg.to_persisted()) {
        ctrl.report_db_error("save phone PM message", &e);
    }
    history.push(user_msg);
    ctrl.spawn_turn_from_history(
        conv_id,
        history,
        None,
        // Only the dedicated PM thread pins to the local instance; a
        // picked desktop conversation keeps its own model routing.
        if is_pm_thread {
            pm_local_instance_id(ctrl)
        } else {
            None
        },
        None,
    );
    Ok(())
}

/// Recent PM chat history for the phone (user/assistant text only,
/// last 50, oldest first), plus whether a turn is currently running.
pub fn pm_chat_history_value(ctrl: &AppController, conversation_id: Option<&str>) -> Value {
    let store = &ctrl.conversations_db;
    let requested = conversation_id.map(str::trim).filter(|s| !s.is_empty());
    let resolved: Option<(String, String)> = match requested {
        Some(id) => store
            .get_conversation(id)
            .ok()
            .flatten()
            .filter(|c| !c.archived)
            .map(|c| (c.id.clone(), c.title.clone())),
        None => pm_existing_conversation_id(ctrl).and_then(|id| {
            store
                .get_conversation(&id)
                .ok()
                .flatten()
                .map(|c| (c.id.clone(), c.title.clone()))
        }),
    };
    let conv_id = resolved.as_ref().map(|(id, _)| id.clone());
    let (messages, active) = match conv_id.as_deref() {
        Some(cid) => {
            let active = ctrl.runtime_for(cid).is_active();
            let msgs = store
                .get_conversation(cid)
                .ok()
                .flatten()
                .map(|conv| {
                    let texts: Vec<Value> = conv
                        .messages
                        .iter()
                        .map(|m| m.to_chat_message())
                        .filter_map(|msg| {
                            let role = match msg.role {
                                ChatRole::User => "user",
                                ChatRole::Assistant => "assistant",
                                _ => return None,
                            };
                            let text: Vec<&str> = msg
                                .parts
                                .iter()
                                .filter_map(|p| match p {
                                    MessagePart::Text(t) => Some(t.as_str()),
                                    _ => None,
                                })
                                .collect();
                            let text = text.join(" ");
                            if text.trim().is_empty() {
                                None
                            } else {
                                Some(json!({
                                    "role": role,
                                    "text": pm_preview(&text, 4000),
                                    "timestamp_epoch_ms": msg.timestamp_epoch_ms,
                                }))
                            }
                        })
                        .collect();
                    let skip = texts.len().saturating_sub(50);
                    texts.into_iter().skip(skip).collect::<Vec<Value>>()
                })
                .unwrap_or_default();
            (msgs, active)
        }
        None => (Vec::new(), false),
    };
    let model = {
        let candidates = ctrl.build_candidates();
        let chosen = candidates
            .iter()
            .find(|c| c.service.is_on_device)
            .or_else(|| candidates.first());
        chosen
            .map(|c| {
                c.fallback_display_name
                    .clone()
                    .unwrap_or_else(|| c.service.display_name.to_string())
            })
            .unwrap_or_default()
    };
    tracing::info!(
        conversation_id = ?conv_id,
        count = messages.len(),
        "pm_chat_history served"
    );
    json!({
        "messages": messages,
        "active": active,
        "model": model,
        "conversation_id": conv_id,
        "title": resolved.map(|(_, t)| t).unwrap_or_default(),
    })
}

/// S16: shared approve path (debug bridge + relay poller). Decision
/// mapping reuses ui/approvals.rs (the canonical UI path): memory
/// deny is always Dismiss (never destructive Forget); plan approve
/// is one-shot ApproveOnce.
pub fn approve_on_ctrl(
    ctrl: &AppController,
    gate: &str,
    id: u64,
    approved: bool,
) -> Result<bool, String> {
    let kind = approve_gate_kind(gate)?;
    let is_forget = ctrl
        .gates
        .memory
        .pending_requests()
        .iter()
        .find(|r| r.id == id)
        .map(|r| r.is_forget)
        .unwrap_or(false);
    let resolved = match kind {
        ApproveGateKind::Action => ctrl.gates.action.resolve(id, approved),
        ApproveGateKind::Root => ctrl.gates.root.resolve(id, approved),
        ApproveGateKind::Memory => ctrl.gates.memory.resolve(
            id,
            crate::ui::approvals::memory_outcome(approved, is_forget),
        ),
        ApproveGateKind::Plan => ctrl
            .gates
            .plan
            .resolve(id, crate::ui::approvals::plan_decision(approved)),
        ApproveGateKind::Soul => ctrl.gates.soul.resolve(id, approved),
    };
    Ok(resolved)
}

/// Strict preset parse for the agent CLI bridge (unlike
/// `SafetyPreset::from_name`, unknown values are an error, never a
/// silent Standard fallback — a typo must not widen or narrow access).
fn parse_preset_arg(raw: &str) -> Result<SafetyPreset, String> {
    match raw.trim() {
        "safe" => Ok(SafetyPreset::Safe),
        "standard" => Ok(SafetyPreset::Standard),
        "full_access" => Ok(SafetyPreset::FullAccess),
        other => Err(format!(
            "Unknown preset '{other}'. Use safe, standard or full_access."
        )),
    }
}

/// Which consent gate an `/approve` call targets. Parsed strictly (after
/// trimming, case-insensitive) so a typo'd gate name errors instead of
/// silently answering nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApproveGateKind {
    Action,
    Root,
    Memory,
    Plan,
    Soul,
}

fn approve_gate_kind(raw: &str) -> Result<ApproveGateKind, String> {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "action" => Ok(ApproveGateKind::Action),
        "root" => Ok(ApproveGateKind::Root),
        "memory" => Ok(ApproveGateKind::Memory),
        "plan" => Ok(ApproveGateKind::Plan),
        "soul" => Ok(ApproveGateKind::Soul),
        _ => Err(format!(
            "Unknown gate '{trimmed}'. Use action, root, memory, plan or soul."
        )),
    }
}

/// Expands workspace `@path` or `@path:start-end` mentions inline (safely confined to
/// `workspace_root`, up to 6 files, 400 lines / 16 KiB each) so models immediately receive
/// referenced code without burning extra read turns.
pub fn expand_at_mentions_in_prompt(raw: &str, workspace_root: &Path) -> String {
    if !raw.contains('@') || !workspace_root.is_dir() {
        return raw.to_string();
    }
    let Ok(root_canon) = std::fs::canonicalize(workspace_root) else {
        return raw.to_string();
    };
    let mut blocks = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for token in raw.split_whitespace() {
        if blocks.len() >= 6 {
            break;
        }
        let Some(after_at) = token.strip_prefix('@') else {
            continue;
        };
        let clean = after_at
            .trim_end_matches(|c: char| matches!(c, ',' | '.' | ';' | ')' | ']' | '?' | '!'));
        if clean.is_empty()
            || clean.contains("..")
            || clean.starts_with('/')
            || clean.starts_with('\\')
        {
            continue;
        }
        // Optional `:start` or `:start-end` line range.
        let (rel_path, line_range) = match clean.rsplit_once(':') {
            Some((p, range))
                if !p.is_empty() && range.chars().all(|c| c.is_ascii_digit() || c == '-') =>
            {
                let parsed = if let Some((a, b)) = range.split_once('-') {
                    match (a.parse::<usize>(), b.parse::<usize>()) {
                        (Ok(s), Ok(e)) if s >= 1 && e >= s => Some((s, e)),
                        _ => None,
                    }
                } else {
                    range
                        .parse::<usize>()
                        .ok()
                        .filter(|&s| s >= 1)
                        .map(|s| (s, s + 80))
                };
                if parsed.is_some() {
                    (p, parsed)
                } else {
                    (clean, None)
                }
            }
            _ => (clean, None),
        };
        if !seen.insert(rel_path.to_string()) {
            continue;
        }
        let candidate = root_canon.join(rel_path);
        let Ok(canon) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if !canon.starts_with(&root_canon) || !canon.is_file() {
            continue;
        }
        let Ok(bytes) = std::fs::read(&canon) else {
            continue;
        };
        if bytes.iter().take(4096).any(|&b| b == 0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let (start, end) = match line_range {
            Some((s, e)) => (
                s.saturating_sub(1),
                e.min(lines.len()).min(s.saturating_sub(1) + 400),
            ),
            None => (0, lines.len().min(400)),
        };
        let mut snippet = String::new();
        for (i, line) in lines.get(start..end).unwrap_or(&[]).iter().enumerate() {
            let line_str = format!("{:>5}| {}\n", start + i + 1, line);
            if snippet.len() + line_str.len() > 16_384 {
                snippet.push_str("...[truncated]\n");
                break;
            }
            snippet.push_str(&line_str);
        }
        blocks.push(format!("### @{rel_path}\n```\n{}```", snippet));
    }
    if blocks.is_empty() {
        raw.to_string()
    } else {
        format!(
            "{raw}\n\n<referenced_files>\n{}\n</referenced_files>",
            blocks.join("\n\n")
        )
    }
}

fn resolve_subagent_candidates(
    settings: &gestu_storage::settings::AppSettings,
    base: Vec<ProviderCandidate>,
    req_model: Option<&str>,
    req_effort: Option<&str>,
) -> Vec<ProviderCandidate> {
    if base.is_empty() {
        return base;
    }
    let total_privacy = settings.total_privacy_mode();
    let mut out = base;

    if let Some(raw_model) = req_model.map(str::trim).filter(|s| !s.is_empty()) {
        let low = raw_model.to_ascii_lowercase();
        let primary_is_free_managed = out[0].credentials.is_free_managed_route;
        // 1. Exact/case-insensitive match against configured candidate model_id or service.id.
        if let Some(pos) = out.iter().position(|c| {
            (!total_privacy || gestu_llm::catalog::is_local_endpoint(&c.service, &c.credentials))
                && (c.credentials.model_id.eq_ignore_ascii_case(raw_model)
                    || c.service.id.eq_ignore_ascii_case(raw_model))
        }) {
            if pos > 0 {
                let chosen = out.remove(pos);
                out.insert(0, chosen);
            }
        } else if let Some(tier_pos) = match_tier_candidate(&out, &low, total_privacy, primary_is_free_managed) {
            if tier_pos > 0 {
                let chosen = out.remove(tier_pos);
                out.insert(0, chosen);
            }
        } else {
            // 3. Direct model ID override on a matching BYOK provider (never mutate managed routes).
            let target_provider = infer_provider_for_model(&low);
            if let Some(pos) = out.iter().position(|c| {
                !c.credentials.is_managed_route
                    && !c.credentials.is_free_managed_route
                    && (!primary_is_free_managed || target_provider == Some(c.service.id))
                    && (!total_privacy
                        || gestu_llm::catalog::is_local_endpoint(&c.service, &c.credentials))
                    && (target_provider == Some(c.service.id)
                        || target_provider.is_none() && c.service.id == out[0].service.id)
            }) {
                let mut chosen = out.remove(pos);
                chosen.credentials.model_id = raw_model.to_string();
                out.insert(0, chosen);
            } else {
                tracing::debug!(
                    requested_model = raw_model,
                    "subagent model override could not be matched to a permitted provider; keeping parent model"
                );
            }
        }
    }

    if let Some(eff) = req_effort.map(str::trim).filter(|s| !s.is_empty()) {
        out[0].credentials.thinking_effort = eff.to_string();
    }
    out
}

fn match_tier_candidate(
    candidates: &[ProviderCandidate],
    tier: &str,
    total_privacy: bool,
    primary_is_free_managed: bool,
) -> Option<usize> {
    let want_fast = matches!(tier, "fast" | "cheap" | "haiku" | "flash" | "small");
    let want_balanced = matches!(tier, "balanced" | "sonnet" | "mid" | "medium");
    let want_strong = matches!(tier, "strong" | "opus" | "frontier" | "heavy" | "best");
    if !(want_fast || want_balanced || want_strong) {
        return None;
    }
    // Never silently jump from Free managed cloud onto a paid personal key for a generic tier alias.
    if primary_is_free_managed {
        return Some(0);
    }
    candidates.iter().position(|c| {
        if total_privacy && !gestu_llm::catalog::is_local_endpoint(&c.service, &c.credentials) {
            return false;
        }
        let m = c.credentials.model_id.to_ascii_lowercase();
        if want_fast {
            m.contains("haiku")
                || m.contains("flash")
                || m.contains("mini")
                || m.contains("nano")
                || m.contains("lite")
                || m.contains("fast")
        } else if want_balanced {
            m.contains("sonnet") || m.contains("plus") || m.contains("pro-flash")
        } else {
            m.contains("opus")
                || m.contains("ultra")
                || m.contains("max")
                || m.contains("fable")
                || m.contains("frontier")
        }
    })
}

fn infer_provider_for_model(model_lower: &str) -> Option<&'static str> {
    if model_lower.contains("claude") {
        Some("anthropic")
    } else if model_lower.starts_with("gpt-")
        || model_lower.starts_with("o3")
        || model_lower.starts_with("o4")
    {
        Some("openai")
    } else if model_lower.contains("gemini") {
        Some("google")
    } else if model_lower.contains("deepseek") {
        Some("deepseek")
    } else if model_lower.contains("grok") {
        Some("xai")
    } else if model_lower.contains("muse") {
        Some("meta")
    } else {
        None
    }
}

struct AppSubagentRunner {
    ctrl: std::sync::Weak<AppController>,
}

impl gestu_tools::subagent::SubagentRunner for AppSubagentRunner {
    fn run(
        &self,
        req: gestu_tools::subagent::SubagentRequest,
    ) -> gestu_tools::subagent::SubagentFuture {
        let weak = self.ctrl.clone();
        Box::pin(async move {
            let Some(ctrl) = weak.upgrade() else {
                return Err("Gestu Desktop controller is shutting down.".into());
            };
            let candidates = resolve_subagent_candidates(
                &ctrl.settings,
                ctrl.build_candidates(),
                req.model.as_deref(),
                req.effort.as_deref(),
            );
            if candidates.is_empty() {
                return Err("No AI model or provider is configured for subagents.".into());
            }

            let is_worktree = req.mode == "worktree";
            let is_shell_mode = req.mode == "shell";
            let full_access = ctrl.is_full_access_effective();
            // Always grant `allow_shell` so `readonly` subagents get strictly sandboxed
            // read-only PowerShell (`SandboxMode::ReadOnly`, no network, no bg daemons),
            // while `shell` and `worktree` subagents get workspace PowerShell.
            let allow_shell = true;
            let allow_browser = req.browser_profile.is_some();
            let mut created_branch: Option<String> = req.existing_branch.clone();
            let mut resolved_repo_root: Option<PathBuf> = None;
            let run_root = if is_worktree && !req.reuse_workspace {
                let candidate_ws = req.workspace_dir.clone();
                let harness_ws = ctrl.harness.workspace_root();
                let top = tokio::task::spawn_blocking(move || {
                    if let Ok(t) = gestu_tools::git::top_level(&candidate_ws) {
                        return Ok(t);
                    }
                    if harness_ws.is_dir()
                        && let Ok(t) = gestu_tools::git::top_level(&harness_ws)
                    {
                        return Ok(t);
                    }
                    Err(format!(
                        "Worktree subagent requires a git repository (checked '{}'). Pass `workspace` pointing to a git repo folder or use mode='shell'/'readonly'.",
                        candidate_ws.display()
                    ))
                })
                .await
                .map_err(|e| format!("Failed resolving git repository for worktree subagent: {e}"))??;
                let slug: String = req
                    .role
                    .to_ascii_lowercase()
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                    .take(24)
                    .collect();
                let short_id = &Uuid::new_v4().simple().to_string()[..6];
                let branch = format!("gestu/sub-{}-{short_id}", slug.trim_matches('-'));
                let wt_dir = top.join(".gestu-worktrees").join(format!("sub-{short_id}"));
                let top_clone = top.clone();
                let wt_clone = wt_dir.clone();
                let br_clone = branch.clone();
                tokio::task::spawn_blocking(move || {
                    gestu_tools::git::create_worktree(&top_clone, &wt_clone, &br_clone, None)
                })
                .await
                .map_err(|e| format!("Failed creating git worktree: {e}"))??;
                gestu_tools::subagent::SubagentManager::global().register_worktree(
                    &req.agent_id,
                    &wt_dir,
                    &top,
                    &branch,
                    &ctrl.data_dir,
                );
                resolved_repo_root = Some(top);
                created_branch = Some(branch);
                wt_dir
            } else {
                req.workspace_dir.clone()
            };

            let child_conv_id = format!("subagent-{}", req.agent_id);
            let mut ctx = tool_context_for_root(
                ctrl.registry.context.as_ref(),
                run_root.clone(),
                Some(child_conv_id.clone()),
            );
            ctx.unattended = true;
            ctx.subagent_mode = Some(req.mode.clone());
            ctx.browser_profile = req.browser_profile.clone();

            // Preserve configured Shared Folders for normal-Chat readonly/shell subagents using
            // the default workspace, while confining worktree / explicit workspace subagents strictly.
            let child_registry = if !is_worktree && run_root == ctrl.registry.context.workspace_dir
            {
                ctrl.registry.with_context_keeping_shared_folders(ctx)
            } else {
                ctrl.registry.with_context(ctx)
            };

            let preset = if (is_worktree || is_shell_mode) && full_access {
                SafetyPreset::FullAccess
            } else if is_worktree || is_shell_mode {
                SafetyPreset::Standard
            } else {
                SafetyPreset::Safe
            };
            let budget_secs = if is_worktree || is_shell_mode {
                300
            } else {
                180
            };
            // Depth 1 strictly prevents recursive subagent spawning (DispatchScope invariant).
            let scope = DispatchScope {
                preset,
                root: run_root.clone(),
                max_wallclock_s: budget_secs,
                unattended: true,
                depth: 1,
                allow_shell,
                allow_browser,
            };
            let is_local_target = gestu_llm::catalog::is_local_endpoint(
                &candidates[0].service,
                &candidates[0].credentials,
            );
            let (child_cat, child_loaded) =
                scope.with_catalog(|| child_registry.catalog_sections_for(is_local_target));
            let scoped = Arc::new(ScopedExecutor::new(child_registry, scope));
            // An approved interactive worker also runs without prompts. Only jobs
            // delegated by the scheduler inherit the background permission switches.
            let worker: Arc<dyn gestu_llm::engine::ToolExecutor> = if req.background_parent {
                Arc::new(gestu_win::scheduler::UnattendedToolPolicy::new(
                    scoped,
                    ctrl.settings.clone(),
                ))
            } else {
                scoped
            };

            let rt = ChatPromptRuntimeContext {
                platform: "Windows Subagent".into(),
                model_id: candidates[0].credentials.model_id.clone(),
                provider_name: candidates[0].service.display_name.to_string(),
            };
            let variant = if is_local_target {
                SystemPromptVariant::ChatLocal
            } else {
                SystemPromptVariant::ChatRemote
            };
            let shared_dirs: Vec<String> =
                if !is_worktree && run_root == ctrl.registry.context.workspace_dir {
                    let mut dirs = vec![run_root.display().to_string()];
                    for sf in ctrl.settings.shared_folders() {
                        dirs.push(sf.path);
                    }
                    dirs
                } else {
                    vec![run_root.display().to_string()]
                };
            let mut sys_prompt = build_chat_system_prompt(&ChatSystemPromptParams {
                variant: Some(variant),
                soul: "You are an isolated child subagent working on behalf of Gestu's parent agent. Be thorough, cite exact file paths and line numbers, never fabricate outputs, and return a dense, concrete summary.",
                has_tools: true,
                memory_enabled: false,
                memory_writes_paused: true,
                scheduling_enabled: false,
                memory_instructions: "",
                general_memories: &[],
                preference_memories: &[],
                learning_memories: &[],
                error_memories: &[],
                heartbeat_additions: &[],
                shared_folders: &shared_dirs,
                on_managed_route: candidates[0].credentials.is_managed_route,
                tool_catalog_section: child_cat.as_deref(),
                loaded_tools_section: child_loaded.as_deref(),
                pinned_notes: None,
                runtime: Some(&rt),
                dynamic_ui: false,
                vector_art: false,
                email_accounts: Vec::new(),
                last_ui_issues: None,
                last_widget_report: None,
                installed_skill_ids: &[],
                active_skill_ids: &[],
                user_prompt: Some(&req.prompt),
                workspace_hint: Some(&run_root.display().to_string()),
            });
            if let Some(ws_inst) = gestu_tools::harness::render_workspace_instructions(&run_root) {
                sys_prompt.push_str("\n\n");
                sys_prompt.push_str(&ws_inst);
            }
            let shell_guidance = if !is_worktree && !is_shell_mode {
                "- PowerShell (`execute_shell_command`) is enabled in strict read-only sandbox mode (no file writes, no network) for inspection and diagnostics.\n"
            } else {
                "- PowerShell (`execute_shell_command`) is enabled for commands, tests, builds, and diagnostics inside your workspace.\n"
            };
            let browser_guidance = match req.browser_profile.as_deref() {
                Some(prof) => format!(
                    "- Isolated WebView2 browser profile: `{prof}` (your cookies, logins, storage, and multi-tab `browser_tabs` sessions are isolated from the user's `default` profile; do NOT attempt to switch or purge profiles).\n"
                ),
                None => "- Browser tools are disabled for this subagent.\n".to_string(),
            };
            let branch_guidance = created_branch
                .as_deref()
                .map(|b| format!("- Git worktree branch: `{b}`\n"))
                .unwrap_or_default();
            let team_id = req
                .parent_conversation_id
                .as_deref()
                .unwrap_or("default");
            let team_block = gestu_tools::team::TeamHub::global().format_team_coordination_block(
                team_id,
                &req.agent_id,
                gestu_tools::subagent::SubagentManager::global(),
            );
            sys_prompt.push_str(&format!(
                "\n\n## Subagent Role: {} ({})\n- Mode: {}\n- Model: {}\n- Effort: {}\n- Workspace root: {}\n\
                 {branch_guidance}{shell_guidance}{browser_guidance}\
                 - You cannot spawn nested subagents. Stay focused on your assigned scope and return concrete findings or verification results.\n\n{team_block}\n",
                req.role,
                req.agent_id,
                req.mode,
                candidates[0].credentials.model_id,
                candidates[0].credentials.thinking_effort,
                run_root.display(),
            ));

            let buffered_peer_msgs = gestu_tools::team::TeamHub::global().drain_inbox(
                team_id,
                &req.agent_id,
                true,
                false,
                &ctrl.data_dir,
            );
            let mut prompt_text = req.prompt.clone();
            if !buffered_peer_msgs.is_empty() {
                prompt_text.push_str("\n\n[Unread team messages received before this turn]\n");
                for m in buffered_peer_msgs {
                    prompt_text.push_str(&format!(
                        "- From {} ({}): {}\n",
                        m.from_role, m.from_id, m.content
                    ));
                }
            }
            let user_msg = ChatMessage {
                id: Uuid::new_v4().to_string(),
                role: ChatRole::User,
                parts: vec![MessagePart::Text(prompt_text)],
                attachments: Vec::new(),
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: Utc::now().timestamp_millis(),
                stat: None,
                created_files: Vec::new(),
            };
            let prior_len = req.prior_history.len();
            gestu_tools::subagent::SubagentManager::global()
                .begin_live_turn(&req.agent_id, user_msg.clone());
            if let Some(ref parent_conv) = req.parent_conversation_id {
                crate::ui::agents::auto_open_on_spawn(&ctrl, parent_conv, &req.agent_id);
            }
            let mut turn_history = req.prior_history;
            turn_history.push(user_msg);

            let start = Instant::now();
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let timed_out = Arc::new(AtomicBool::new(false));
            let timed_out_timer = Arc::clone(&timed_out);
            let cancel_tx_timer = cancel_tx.clone();
            let timer = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(budget_secs)).await;
                timed_out_timer.store(true, Ordering::SeqCst);
                let _ = cancel_tx_timer.send(true);
            });
            let ext_bridge = req.cancel_rx.map(|mut ext_rx| {
                let tx = cancel_tx.clone();
                tokio::spawn(async move {
                    if *ext_rx.borrow() {
                        let _ = tx.send(true);
                        return;
                    }
                    while ext_rx.changed().await.is_ok() {
                        if *ext_rx.borrow() {
                            let _ = tx.send(true);
                            break;
                        }
                    }
                })
            });

            let (sub_ev_tx, mut sub_ev_rx) =
                tokio::sync::mpsc::unbounded_channel::<gestu_llm::engine::TurnEvent>();
            let ctrl_prog = ctrl.clone();
            let prog_agent_id = req.agent_id.clone();
            let prog_role = req.role.clone();
            let prog_parent_conv = req.parent_conversation_id.clone();
            let prog_start = start;
            let prog_task = tokio::spawn(async move {
                let mut tool_calls = 0usize;
                let mut last_ui_ping = Instant::now() - Duration::from_secs(1);
                let _ = ctrl_prog.ui_tx.send(UiNotification::Refresh);
                while let Some(ev) = sub_ev_rx.recv().await {
                    let mut should_refresh = false;
                    match ev {
                        gestu_llm::engine::TurnEvent::ToolCallStarted { name, .. } => {
                            tool_calls += 1;
                            let secs = prog_start.elapsed().as_secs();
                            let activity = format!(
                                "Running {name} ({tool_calls} tool{}, {secs}s)",
                                if tool_calls == 1 { "" } else { "s" }
                            );
                            gestu_tools::subagent::SubagentManager::global().report_progress(
                                &prog_agent_id,
                                tool_calls,
                                Some(name),
                                Some(activity.clone()),
                            );
                            if Some(read_recover(&ctrl_prog.current_conversation_id).as_str())
                                == prog_parent_conv.as_deref()
                                && ctrl_prog.is_streaming.load(Ordering::SeqCst)
                                && let Ok(mut slot) = ctrl_prog.stream_status.write()
                            {
                                *slot = format!("Subagent '{prog_role}': {activity}");
                            }
                            should_refresh = true;
                        }
                        gestu_llm::engine::TurnEvent::ToolCallFinished { .. } => {
                            let secs = prog_start.elapsed().as_secs();
                            let activity = format!(
                                "Analyzing results ({tool_calls} tool{}, {secs}s)",
                                if tool_calls == 1 { "" } else { "s" }
                            );
                            gestu_tools::subagent::SubagentManager::global().report_progress(
                                &prog_agent_id,
                                tool_calls,
                                None,
                                Some(activity.clone()),
                            );
                            if Some(read_recover(&ctrl_prog.current_conversation_id).as_str())
                                == prog_parent_conv.as_deref()
                                && ctrl_prog.is_streaming.load(Ordering::SeqCst)
                                && let Ok(mut slot) = ctrl_prog.stream_status.write()
                            {
                                *slot = format!("Subagent '{prog_role}': {activity}");
                            }
                            should_refresh = true;
                        }
                        gestu_llm::engine::TurnEvent::MessageAppended(msg) => {
                            gestu_tools::subagent::SubagentManager::global()
                                .append_live_message(&prog_agent_id, (*msg).clone());
                            should_refresh = true;
                        }
                        gestu_llm::engine::TurnEvent::ReasoningDelta(delta) => {
                            gestu_tools::subagent::SubagentManager::global().append_live_delta(
                                &prog_agent_id,
                                None,
                                Some(&delta),
                            );
                            if last_ui_ping.elapsed() >= Duration::from_millis(350) {
                                should_refresh = true;
                            }
                        }
                        gestu_llm::engine::TurnEvent::TextDelta(delta) => {
                            gestu_tools::subagent::SubagentManager::global().append_live_delta(
                                &prog_agent_id,
                                Some(&delta),
                                None,
                            );
                            if last_ui_ping.elapsed() >= Duration::from_millis(350) {
                                let secs = prog_start.elapsed().as_secs();
                                let activity = format!(
                                    "Writing summary ({tool_calls} tool{}, {secs}s)",
                                    if tool_calls == 1 { "" } else { "s" }
                                );
                                gestu_tools::subagent::SubagentManager::global().report_progress(
                                    &prog_agent_id,
                                    tool_calls,
                                    None,
                                    Some(activity),
                                );
                                should_refresh = true;
                            }
                        }
                        _ => {}
                    }
                    if should_refresh && last_ui_ping.elapsed() >= Duration::from_millis(350) {
                        last_ui_ping = Instant::now();
                        let _ = ctrl_prog.ui_tx.send(UiNotification::Refresh);
                    }
                }
            });

            let mut peer_rx = gestu_tools::subagent::SubagentManager::global()
                .attach_peer_channel(&req.agent_id);
            let turn_res = ctrl
                .engine
                .run_turn_with_options(
                    TurnParams {
                        candidates,
                        history: turn_history,
                        system_prompt: Some(sys_prompt),
                        request_timeout: Some(Duration::from_secs(budget_secs.min(180))),
                        allow_tools: true,
                    },
                    Some(worker.as_ref()),
                    Some(&sub_ev_tx),
                    Some(&cancel_rx),
                    TurnOptions {
                        total_privacy: Some(ctrl.settings.total_privacy_mode()),
                        // ScopedExecutor enforces preset & readonly file-write protection directly;
                        // setting dry_run=false allows execute_shell_command to run when permitted.
                        dry_run: Some(false),
                        steering_rx: Some(&mut peer_rx),
                        wire_tap_agent: Some(format!(
                            "main/{}",
                            req.role
                                .trim()
                                .to_ascii_lowercase()
                                .chars()
                                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                                .collect::<String>()
                                .trim_matches('-')
                        )),
                        ..Default::default()
                    },
                )
                .await;
            drop(sub_ev_tx);
            let _ = prog_task.await;
            timer.abort();
            if let Some(h) = ext_bridge {
                h.abort();
            }

            let history = turn_res.map_err(|e| {
                if timed_out.load(Ordering::SeqCst) {
                    format!(
                        "Subagent '{}' timed out after {}s wallclock budget.",
                        req.role, budget_secs
                    )
                } else {
                    format!("Subagent '{}' failed: {e}", req.role)
                }
            })?;
            let summary = history
                .iter()
                .rev()
                .find(|m| m.role == ChatRole::Assistant && !m.text().trim().is_empty())
                .map(|m| m.text())
                .unwrap_or_else(|| "(subagent returned empty response)".to_string());
            let tool_calls = history[prior_len..]
                .iter()
                .filter(|m| m.role == ChatRole::Tool)
                .count();

            let diff_stat = if is_worktree {
                let wt_stat = run_root.clone();
                tokio::task::spawn_blocking(move || {
                    gestu_tools::git::status_porcelain(&wt_stat)
                        .ok()
                        .map(|v| v.join("\n"))
                })
                .await
                .ok()
                .flatten()
            } else {
                None
            };

            Ok(json!({
                "success": true,
                "role": req.role,
                "mode": req.mode,
                "workspace": run_root.display().to_string(),
                "repo_root": resolved_repo_root.as_ref().map(|p| p.display().to_string()),
                "branch": created_branch,
                "browser_profile": req.browser_profile,
                "changed_files": diff_stat,
                "tool_calls": tool_calls,
                "elapsed_ms": start.elapsed().as_millis() as i64,
                "summary": summary,
                "_history": history,
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_at_mentions_inlines_files_line_ranges_and_blocks_escapes() {
        let tmp = std::env::temp_dir().join(format!("gestu-mention-{}", Uuid::new_v4()));
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("src/lib.rs"), "line1\nline2\nline3\nline4\n").unwrap();
        let expanded = expand_at_mentions_in_prompt(
            "Check @src/lib.rs:2-3 and ignore @../outside.txt please.",
            &tmp,
        );
        assert!(expanded.contains("<referenced_files>"), "{expanded}");
        assert!(expanded.contains("### @src/lib.rs"), "{expanded}");
        assert!(expanded.contains("2| line2"), "{expanded}");
        assert!(expanded.contains("3| line3"), "{expanded}");
        assert!(!expanded.contains("1| line1"), "{expanded}");
        assert!(!expanded.contains("outside.txt\n"), "{expanded}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_preset_arg_is_strict() {
        assert_eq!(parse_preset_arg("safe").unwrap(), SafetyPreset::Safe);
        assert_eq!(
            parse_preset_arg("standard").unwrap(),
            SafetyPreset::Standard
        );
        assert_eq!(
            parse_preset_arg("full_access").unwrap(),
            SafetyPreset::FullAccess
        );
        assert_eq!(parse_preset_arg(" safe ").unwrap(), SafetyPreset::Safe);
        let err = parse_preset_arg("yolo").unwrap_err();
        assert_eq!(
            err,
            "Unknown preset 'yolo'. Use safe, standard or full_access."
        );
        assert!(parse_preset_arg("").is_err());
        assert!(parse_preset_arg("FULL_ACCESS").is_err());
    }

    #[test]
    fn sort_conversations_mirrors_sql_order() {
        fn conv(id: &str, pinned: bool, updated: i64, created: i64) -> Conversation {
            Conversation {
                id: id.into(),
                messages: Vec::new(),
                created_at: created,
                updated_at: updated,
                title: id.into(),
                r#type: "chat".into(),
                shell_transcript: Vec::new(),
                pinned,
                folder_id: None,
                archived: false,
                pinned_notes: String::new(),
                project_id: None,
                worktree_id: None,
                work_task_id: None,
            }
        }
        let mut v = vec![
            conv("b", false, 300, 100),
            conv("a", true, 100, 50),
            conv("c", false, 300, 200),
            conv("d", false, 400, 10),
        ];
        sort_conversations(&mut v);
        let ids: Vec<&str> = v.iter().map(|c| c.id.as_str()).collect();
        // pinned first; then updatedAt desc; tie broken by createdAt desc.
        assert_eq!(ids, vec!["a", "d", "c", "b"]);
    }

    #[test]
    fn cap_side_context_keeps_newest_within_budget() {
        let pairs = vec![
            (ChatRole::User, "aaaa".into()),
            (ChatRole::Assistant, "bbbb".into()),
            (ChatRole::User, "cccc".into()),
        ];
        let kept = cap_side_context(pairs.clone(), 9);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].1, "bbbb");
        assert_eq!(kept[1].1, "cccc");
        let all = cap_side_context(pairs, 100);
        assert_eq!(all.len(), 3);
        assert!(cap_side_context(vec![], 10).is_empty());
        // Single oversized message is still kept (never empty when input non-empty).
        let big = cap_side_context(vec![(ChatRole::User, "x".repeat(50))], 10);
        assert_eq!(big.len(), 1);
    }

    #[test]
    fn approve_gate_kind_is_strict_but_forgiving_on_case_and_space() {
        assert_eq!(
            approve_gate_kind("action").unwrap(),
            ApproveGateKind::Action
        );
        assert_eq!(approve_gate_kind("root").unwrap(), ApproveGateKind::Root);
        assert_eq!(
            approve_gate_kind("memory").unwrap(),
            ApproveGateKind::Memory
        );
        assert_eq!(approve_gate_kind("plan").unwrap(), ApproveGateKind::Plan);
        assert_eq!(approve_gate_kind("soul").unwrap(), ApproveGateKind::Soul);
        assert_eq!(
            approve_gate_kind(" Action ").unwrap(),
            ApproveGateKind::Action
        );
        let err = approve_gate_kind("bogus").unwrap_err();
        assert_eq!(
            err,
            "Unknown gate 'bogus'. Use action, root, memory, plan or soul."
        );
        assert!(approve_gate_kind("").is_err());
    }

    fn geom(x: f32, y: f32, w: f32, h: f32) -> WindowGeometry {
        WindowGeometry {
            x,
            y,
            width: w,
            height: h,
        }
    }

    #[test]
    fn geometry_debouncer_coalesces_rapid_resizes_and_flushes_latest() {
        let mut deb = GeometryDebouncer::default();
        let initial = geom(100.0, 100.0, 1000.0, 700.0);
        deb.seed_saved(initial);

        // Identical geometry does not schedule a save
        assert_eq!(deb.record(initial), None);

        // Rapid resize burst supersedes earlier revisions
        let r1 = deb
            .record(geom(100.0, 100.0, 1050.0, 700.0))
            .expect("rev 1");
        let r2 = deb
            .record(geom(100.0, 100.0, 1100.0, 720.0))
            .expect("rev 2");
        assert_ne!(r1, r2);
        // Duplicate of pending geometry is ignored
        assert_eq!(deb.record(geom(100.0, 100.0, 1100.0, 720.0)), None);

        // Stale timer revision is a no-op
        assert_eq!(deb.take_if_revision(r1), None);
        // Matching timer revision commits and clears pending
        assert_eq!(
            deb.take_if_revision(r2),
            Some(geom(100.0, 100.0, 1100.0, 720.0))
        );
        assert_eq!(deb.take_if_revision(r2), None);
        assert_eq!(deb.flush(), None);

        // Resizing then flushing on shutdown persists the latest geometry immediately
        let r3 = deb.record(geom(50.0, 60.0, 1280.0, 800.0)).expect("rev 3");
        assert_eq!(deb.flush(), Some(geom(50.0, 60.0, 1280.0, 800.0)));
        // Late timer after shutdown flush is a no-op
        assert_eq!(deb.take_if_revision(r3), None);
    }

    #[test]
    fn stream_refresh_throttler_coalesces_bursts_at_target_cadence() {
        let interval = Duration::from_millis(25);
        let mut t = StreamRefreshThrottler::new(interval);
        let t0 = Instant::now();

        // First delta flushes immediately for zero TTFT latency
        assert!(t.on_delta(t0));
        assert_eq!(t.next_flush_delay(t0), None);

        // Rapid deltas within the window coalesce into one pending flush
        assert!(!t.on_delta(t0 + Duration::from_millis(2)));
        assert!(!t.on_delta(t0 + Duration::from_millis(5)));
        assert!(!t.on_delta(t0 + Duration::from_millis(10)));
        assert_eq!(
            t.next_flush_delay(t0 + Duration::from_millis(10)),
            Some(Duration::from_millis(15))
        );

        // Timer firing flushes once and clears pending
        assert!(t.take_pending(t0 + Duration::from_millis(25)));
        assert!(!t.take_pending(t0 + Duration::from_millis(26)));

        // Non-delta immediate transition resets pending state
        assert!(!t.on_delta(t0 + Duration::from_millis(30)));
        t.mark_sent(t0 + Duration::from_millis(32));
        assert!(!t.take_pending(t0 + Duration::from_millis(40)));
    }

    fn sample_msg(role: ChatRole, text: &str) -> ChatMessage {
        ChatMessage {
            id: Uuid::new_v4().to_string(),
            role,
            parts: vec![MessagePart::Text(text.to_string())],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 1_700_000_000_000,
            stat: None,
            created_files: Vec::new(),
        }
    }

    #[test]
    fn message_version_store_cycles_versions_and_truncates_cleanly() {
        let mut store = MessageVersionStore::default();
        let v1 = sample_msg(ChatRole::Assistant, "First answer");
        let v2 = sample_msg(ChatRole::Assistant, "Second answer");
        let v3 = sample_msg(ChatRole::Assistant, "Third answer");

        store.record_existing("conv-1", 1, v1);
        assert_eq!(store.info("conv-1", 1), None); // single version hides switcher

        store.push_new_version("conv-1", 1, v2);
        assert_eq!(store.info("conv-1", 1), Some((2, 2)));

        store.push_new_version("conv-1", 1, v3);
        assert_eq!(store.info("conv-1", 1), Some((3, 3)));

        let switched = store.switch("conv-1", 1, -1).expect("prev");
        assert_eq!(switched.text(), "Second answer");
        assert_eq!(store.info("conv-1", 1), Some((2, 3)));

        let wrapped = store.switch("conv-1", 1, 2).expect("wrap");
        assert_eq!(wrapped.text(), "First answer");
        assert_eq!(store.info("conv-1", 1), Some((1, 3)));

        store.truncate_from("conv-1", 1);
        assert_eq!(store.info("conv-1", 1), None);
    }

    #[test]
    fn build_branched_conversation_clones_prefix_with_fresh_ids() {
        let msgs = vec![
            sample_msg(ChatRole::User, "Hello"),
            sample_msg(ChatRole::Assistant, "Hi there"),
            sample_msg(ChatRole::User, "Later turn"),
        ];
        let branched =
            build_branched_conversation("Project Plan", &msgs, 1).expect("should branch");
        assert_eq!(branched.title, "Project Plan (Branch)");
        assert_eq!(branched.messages.len(), 2);
        assert_ne!(branched.messages[0].id, msgs[0].id);
        assert_ne!(branched.messages[1].id, msgs[1].id);
        assert_eq!(branched.messages[0].to_chat_message().text(), "Hello");
        assert_eq!(branched.messages[1].to_chat_message().text(), "Hi there");

        assert!(build_branched_conversation("Project Plan", &msgs, 99).is_none());
    }

    #[test]
    fn extracts_created_file_metadata_from_fs_write_output() {
        let ok_json = r#"{"ok":true,"created_file":{"path":"C:\\Users\\test\\report.md","name":"report.md","size_bytes":2048}}"#;
        let cf = extract_created_file_from_tool_output(ok_json).expect("created file");
        assert_eq!(cf.path, r"C:\Users\test\report.md");
        assert_eq!(cf.size_bytes, 2048);

        assert!(extract_created_file_from_tool_output("plain text output").is_none());
        assert!(extract_created_file_from_tool_output(r#"{"ok":true}"#).is_none());
    }

    #[test]
    fn maps_local_engine_launch_config_cleanly() {
        let storage_cfg = LocalEngineLaunchConfig {
            selected_local_model_id: "qwen3-4b.gguf".into(),
            gpu_layers: 32,
            vram_headroom_mb: 768,
            threads: 8,
            ctx_size: 16_384,
            flash_attn: true,
            kv_cache_quant: "q8_0".into(),
            kv_cache_in_ram: true,
            moe_cpu_layers: 16,
            ram_cache_mb: 12_288,
            cache_reuse: 256,
            mmproj_path: "mmproj.gguf".into(),
            external_url: String::new(),
            external_api_key: "gestu-lan-client".into(),
            server_exe_path: String::new(),
            share_on_lan: true,
            lan_api_key: "gestu-lan-host".into(),
            idle_unload_minutes: 10,
            model_folders: vec![r"E:\Models".into()],
        };
        let mapped = local_llama_config_from_settings(&storage_cfg, Path::new("C:\\GestuData"));
        assert!(mapped.share_on_lan);
        assert_eq!(mapped.lan_api_key, "gestu-lan-host");
        assert_eq!(mapped.external_server_api_key, "gestu-lan-client");
        assert_eq!(mapped.context_tokens, 16_384);
        assert_eq!(mapped.gpu_layers, 32);
        assert!(mapped.kv_cache_in_ram);
        assert_eq!(mapped.ram_cache_mb, 12_288);
        assert_eq!(mapped.threads, 8);
        assert!(mapped.flash_attention);
        assert!(mapped.vision_projector_enabled);
        assert_eq!(mapped.kv_cache_quant, KvCacheQuant::Q8_0);
        assert_eq!(
            mapped.models_dir,
            Some(PathBuf::from("C:\\GestuData\\models"))
        );
    }

    #[test]
    fn per_conversation_pinned_notes_persist_and_isolate_across_switches() {
        let tmp = std::env::temp_dir().join(format!("gestu-notes-test-{}", Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&tmp);
        let db_path = tmp.join("conversations.db");
        let hex_key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let db = ConversationStore::open(&db_path, hex_key).expect("open sqlcipher db");

        let now = Utc::now().timestamp_millis();
        let make_conv = |id: &str, notes: &str| Conversation {
            id: id.into(),
            messages: Vec::new(),
            created_at: now,
            updated_at: now,
            title: id.into(),
            r#type: Conversation::TYPE_CHAT.into(),
            shell_transcript: Vec::new(),
            pinned: false,
            folder_id: None,
            archived: false,
            pinned_notes: notes.into(),
            project_id: None,
            worktree_id: None,
            work_task_id: None,
        };
        db.upsert_conversation(&make_conv("conv-a", "Alpha initial"))
            .expect("upsert a");
        db.upsert_conversation(&make_conv("conv-b", "Beta initial"))
            .expect("upsert b");

        let slot = Mutex::new(db.get_pinned_notes("conv-a").expect("load a"));
        assert_eq!(*slot.lock().unwrap(), "Alpha initial");

        // Mutate in-memory notes (as `set_pinned_notes` tool does) and switch to conv-b
        *slot.lock().unwrap() = "Alpha updated".into();
        sync_pinned_notes_on_switch(&db, &slot, Some("conv-a"), "conv-b");
        assert_eq!(*slot.lock().unwrap(), "Beta initial");
        assert_eq!(
            db.get_pinned_notes("conv-a").expect("a persisted"),
            "Alpha updated"
        );

        // Mutate conv-b and switch back to conv-a
        *slot.lock().unwrap() = "Beta scratchpad".into();
        sync_pinned_notes_on_switch(&db, &slot, Some("conv-b"), "conv-a");
        assert_eq!(*slot.lock().unwrap(), "Alpha updated");
        assert_eq!(
            db.get_pinned_notes("conv-b").expect("b persisted"),
            "Beta scratchpad"
        );

        // Archive toggle also persists cleanly
        db.set_conversation_archived("conv-b", true)
            .expect("archive b");
        assert!(
            db.get_conversation("conv-b")
                .expect("get b")
                .unwrap()
                .archived
        );

        drop(db);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn response_stat_maps_turn_telemetry_fields() {
        let ts = TurnStats {
            input_tokens: 1200,
            output_tokens: 350,
            cache_hit_tokens: 900,
            cache_miss_tokens: 300,
            context_tokens_used: 1550,
            tok_per_sec: 42.5,
            decode_elapsed_ms: 8235,
            total_elapsed_ms: 9100,
            estimated_cost_usd: Some(0.012),
        };
        let stat = response_stat_from_turn("litert", "Inkling-2-Mini", &ts, 1_700_000_000_000);
        assert_eq!(stat.service_id, "litert");
        assert_eq!(stat.model_id, "Inkling-2-Mini");
        assert_eq!(stat.input_tokens, 1200);
        assert_eq!(stat.output_tokens, 350);
        assert_eq!(stat.cache_hit_tokens, 900);
        assert_eq!(stat.cache_miss_tokens, 300);
        assert_eq!(stat.context_tokens_used, 1550);
        assert_eq!(stat.duration_ms, 9100);
        assert_eq!(stat.tokens_per_second, Some(42.5));

        let zero_tps = TurnStats {
            tok_per_sec: 0.0,
            ..Default::default()
        };
        assert_eq!(
            response_stat_from_turn("openai", "gpt-5", &zero_tps, 0).tokens_per_second,
            None
        );
    }

    #[test]
    fn debug_routes_and_workspace_override_work() {
        for (raw, expected) in [
            ("chat", AppRoute::Chat),
            ("today", AppRoute::Today),
            ("studio", AppRoute::Studio),
            ("harness", AppRoute::Harness),
            ("ledger", AppRoute::Ledger),
            ("projects", AppRoute::Projects),
            ("settings", AppRoute::Settings),
        ] {
            let parsed = AppRoute::from_str(raw).expect(raw);
            assert_eq!(parsed, expected);
            assert_eq!(parsed.as_str(), raw);
        }
        assert_eq!(AppRoute::from_str("unknown"), None);

        let tmp = std::env::temp_dir().join(format!("gestu-ws-override-{}", Uuid::new_v4()));
        let resolved = resolve_gestu_workspace_with_override(Some(tmp.as_os_str()));
        assert_eq!(resolved, tmp);
        assert!(resolved.is_dir());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn extracts_gestu_ui_and_widget_fences_and_accumulates_feedback() {
        let md = "Intro\n```gestu-ui\n{bad json\n```\nMiddle\n```gestu-widget\n<script>fetch('x')</script>\n```\n";
        let uis = extract_fenced_blocks(md, "gestu-ui");
        assert_eq!(uis.len(), 1);
        assert!(crate::ui::dynamic_ui::parse_gestu_ui(&uis[0]).is_none());

        let widgets = extract_fenced_blocks(md, "gestu-widget");
        assert_eq!(widgets.len(), 1);
        let sanitized = crate::live_widget::sanitize(&widgets[0]);
        assert!(crate::live_widget::format_findings_report(&sanitized.findings).is_some());

        let mut map = ConversationFeedbackMap::default();
        map.append("conv-a", "- Issue A");
        map.append("conv-a", "- Issue A");
        map.append("conv-a", "- Issue B");
        map.append("conv-b", "- Issue C");
        assert_eq!(
            map.take("conv-a").as_deref(),
            Some("- Issue A\n- Issue B")
        );
        assert_eq!(map.take("conv-a"), None);
        // Conversation B's feedback is completely isolated from A.
        assert_eq!(map.take("conv-b").as_deref(), Some("- Issue C"));
        assert_eq!(map.take("conv-b"), None);
    }

    #[test]
    fn extract_fenced_blocks_supports_aliases_nested_fences_truncation_and_auto_detection() {
        // 1. Aliases and multi-token info strings (`gestu-ui json`, `interactive_ui`, `live-widget`, `gestu_art`).
        let alias_md = "\
```gestu-ui json
{\"type\":\"card\",\"title\":\"A\",\"children\":[]}
```
```interactive_ui
{\"type\":\"card\",\"title\":\"B\",\"children\":[]}
```
```gestu_ui
{\"type\":\"card\",\"title\":\"C\",\"children\":[]}
```
```live-widget html
<div>ok</div>
```
```gestu_art
<svg viewBox=\"0 0 10 10\"><title>T</title></svg>
```
";
        assert_eq!(extract_fenced_blocks(alias_md, "gestu-ui").len(), 3);
        assert_eq!(extract_fenced_blocks(alias_md, "gestu-widget").len(), 1);
        assert_eq!(extract_fenced_blocks(alias_md, "gestu-art").len(), 1);

        // 2. 4-backtick block containing inner triple-backtick fences must NOT split prematurely.
        let nested_md = "\
````gestu-widget
<pre>
```js
const x = 1;
```
</pre>
````
````markdown
Example only (must be ignored):
```gestu-ui
{\"type\":\"card\",\"children\":[]}
```
````
";
        let nested_widgets = extract_fenced_blocks_detailed(nested_md, "gestu-widget");
        assert_eq!(nested_widgets.len(), 1);
        assert!(nested_widgets[0].closed);
        assert!(nested_widgets[0].content.contains("const x = 1;"));
        assert!(nested_widgets[0].content.contains("</pre>"));
        // The gestu-ui fence inside an outer 4-backtick markdown block must NOT be extracted.
        assert!(extract_fenced_blocks(nested_md, "gestu-ui").is_empty());

        // 3. EOF-unclosed truncated fence is captured with closed == false and concrete diagnostic.
        let truncated_md = "Here is your card:\n```gestu-ui\n{\"type\":\"column\",\"children\":[{\"type\":\"card\"";
        let truncated = extract_fenced_blocks_detailed(truncated_md, "gestu-ui");
        assert_eq!(truncated.len(), 1);
        assert!(!truncated[0].closed);
        let diag = diagnose_gestu_ui_block(&truncated[0]).expect("truncation diagnostic");
        assert!(diag.contains("truncated"));

        // 4. Mislabeled ```json blocks containing Gestu-UI or widget specs are auto-detected,
        //    while ordinary JSON config blocks are ignored.
        let mislabeled_md = "\
```json
{\"type\":\"column\",\"children\":[{\"type\":\"card\",\"children\":[{\"type\":\"choice\",\"id\":\"p\",\"options\":[{\"label\":\"A\",\"value\":\"a\"}]}]}]}
```
```json
{\"title\":\"Savings\",\"inputs\":[{\"id\":\"r\",\"label\":\"Rate\",\"max\":10,\"value\":5}],\"outputs\":[{\"label\":\"Out\",\"formula\":\"r*2\"}]}
```
```json
{\"host\":\"localhost\",\"port\":8080}
```
```html
<input type=\"range\" data-bind=\"rate\"><script>Gestu.state({rate:5});</script>
```
```html
<div class=\"plain\">Hello world</div>
```
";
        let auto_ui = extract_fenced_blocks_detailed(mislabeled_md, "gestu-ui");
        assert_eq!(auto_ui.len(), 1);
        assert!(auto_ui[0].auto_detected);
        assert_eq!(auto_ui[0].lang, "json");
        let ui_tip = diagnose_gestu_ui_block(&auto_ui[0]).expect("should warn against ```json");
        assert!(ui_tip.contains("```gestu-ui"));

        let auto_widgets = extract_fenced_blocks_detailed(mislabeled_md, "gestu-widget");
        assert_eq!(auto_widgets.len(), 2);
        assert!(auto_widgets.iter().all(|w| w.auto_detected));

        // 4b. json5/xhtml aliases and strict widget-spec discrimination (bare {"chart":{}} ignored).
        let extra_md = "\
```json5
{\"title\":\"Calc\",\"inputs\":[{\"id\":\"x\",\"max\":10,\"value\":2}],\"ask\":[\"Why?\"]}
```
```xhtml
<button onclick=\"Gestu.ask('More')\">Ask</button>
```
```json
{\"chart\":{\"foo\":1}}
```
";
        assert_eq!(extract_fenced_blocks(extra_md, "gestu-widget").len(), 2);

        // 5. strip_wrapping_fence unwraps nested ```json / ```` / ~~~ / CRLF before widget_spec::is_spec.
        let wrapped_spec = "```json\r\n{\"inputs\":[{\"id\":\"x\",\"max\":10,\"value\":2}],\"outputs\":[{\"formula\":\"x*3\"}]}\r\n```";
        assert!(crate::widget_spec::is_spec(strip_wrapping_fence(wrapped_spec)));
        let tilde_spec = "~~~\n{\"inputs\":[{\"id\":\"x\",\"max\":10,\"value\":2}],\"outputs\":[{\"formula\":\"x*3\"}]}\n~~~";
        assert!(crate::widget_spec::is_spec(strip_wrapping_fence(tilde_spec)));

        // 6. Concrete JSON syntax error includes line & column numbers.
        let bad_ui = ExtractedFencedBlock {
            content: "{\n  \"type\": \"card\",\n  \"children\": [@@@\n}".into(),
            lang: "gestu-ui".into(),
            closed: true,
            auto_detected: false,
        };
        let err_diag = diagnose_gestu_ui_block(&bad_ui).expect("parse error diagnostic");
        assert!(err_diag.contains("line 3"), "got: {err_diag}");
    }

    #[test]
    fn feedback_map_evicts_oldest_over_capacity_and_voice_mode_disables_dynamic_ui() {
        let mut map = ConversationFeedbackMap::default();
        for i in 0..(MAX_FEEDBACK_CONVERSATIONS + 5) {
            map.append(&format!("conv-{i}"), &format!("- issue {i}"));
        }
        assert_eq!(map.len(), MAX_FEEDBACK_CONVERSATIONS);
        // Oldest 5 entries evicted; newest preserved.
        assert_eq!(map.take("conv-0"), None);
        assert_eq!(map.take("conv-4"), None);
        assert_eq!(map.take("conv-5").as_deref(), Some("- issue 5"));
        assert_eq!(
            map.take(&format!("conv-{}", MAX_FEEDBACK_CONVERSATIONS + 4))
                .as_deref(),
            Some(format!("- issue {}", MAX_FEEDBACK_CONVERSATIONS + 4).as_str())
        );

        // Voice mode disables dynamic_ui/vector_art; normal chat (including read_replies_aloud) keeps them.
        assert_eq!(chat_ui_flags(true, true, true), (false, false));
        assert_eq!(chat_ui_flags(true, false, true), (true, true));
        assert_eq!(chat_ui_flags(true, false, false), (true, false));
        assert_eq!(chat_ui_flags(false, false, true), (false, false));
    }

    /// S2b: dispatch preset resolution — task override wins when set,
    /// settings default otherwise (unknown values follow
    /// `SafetyPreset::from_name`'s documented Standard fallback).
    #[test]
    fn dispatch_preset_resolution_prefers_task_then_settings() {
        assert_eq!(
            AppController::dispatch_preset_for(Some("safe"), SafetyPreset::Standard),
            SafetyPreset::Safe
        );
        assert_eq!(
            AppController::dispatch_preset_for(Some("full_access"), SafetyPreset::Safe),
            SafetyPreset::FullAccess
        );
        assert_eq!(
            AppController::dispatch_preset_for(None, SafetyPreset::FullAccess),
            SafetyPreset::FullAccess
        );
        assert_eq!(
            AppController::dispatch_preset_for(Some("  "), SafetyPreset::Safe),
            SafetyPreset::Safe
        );
        assert_eq!(
            AppController::dispatch_preset_for(Some("garbage"), SafetyPreset::Safe),
            SafetyPreset::Safe
        );
    }

    /// S2b: worktree path/branch naming — `<root>/.gestu-worktrees/<task>`,
    /// branch `gestu/<task>`, with unsafe id characters sanitized.
    #[test]
    fn dispatch_worktree_path_and_branch_are_sanitized() {
        let root = Path::new("C:\\proj");
        assert_eq!(
            AppController::dispatch_worktree_path(root, "abc-123"),
            PathBuf::from("C:\\proj\\.gestu-worktrees\\abc-123")
        );
        assert_eq!(
            AppController::dispatch_branch_name("abc-123"),
            "gestu/abc-123"
        );
        assert_eq!(
            AppController::dispatch_branch_name("a/b c:d"),
            "gestu/a-b-c-d"
        );
        assert_eq!(AppController::dispatch_path_segment("///"), "task");
        assert_eq!(AppController::dispatch_path_segment(""), "task");
    }

    #[test]
    fn update_check_due_table() {
        let day = UPDATE_CHECK_INTERVAL_MS;
        let now = 10 * day;
        // disabled -> false (even when stale)
        assert!(!update_check_due(false, false, 0, now));
        // total privacy -> false (even when enabled + stale)
        assert!(!update_check_due(true, true, 0, now));
        // fresh (< 24h) -> false
        assert!(!update_check_due(true, false, now - day + 1, now));
        assert!(!update_check_due(true, false, now, now));
        // stale (> 24h) -> true
        assert!(update_check_due(true, false, 0, now));
        assert!(update_check_due(true, false, now - day - 1, now));
        // boundary exactly 24h -> true
        assert!(update_check_due(true, false, now - day, now));
        // never checked (0) with enabled -> due once 24h of epoch passed
        assert!(update_check_due(true, false, 0, day));
        assert!(!update_check_due(true, false, 0, day - 1));
    }

    // -- S3b: Projects UI (PM) glue ------------------------------------------
    // Seam note: `AppController::initialize` touches DPAPI, the tray,
    // hotkeys and single-instance, so these tests exercise the pure /
    // store-backed free helpers the controller methods delegate to,
    // against a temp `ConversationStore` (same open pattern as the
    // pinned-notes test above) — never the real user DB.

    fn s3b_temp_store() -> (PathBuf, ConversationStore) {
        let tmp = std::env::temp_dir().join(format!("gestu-s3b-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        let hex_key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let db = ConversationStore::open(&tmp.join("conversations.db"), hex_key)
            .expect("open temp sqlcipher db");
        (tmp, db)
    }

    #[test]
    fn dispatch_status_label_map_is_exact() {
        for (status, expected) in [
            (WorkTaskStatus::Queued, "Waiting to start"),
            (WorkTaskStatus::Running, "Working"),
            (WorkTaskStatus::AwaitingReview, "Needs review"),
            (WorkTaskStatus::ChangesRequested, "Changes requested"),
            (WorkTaskStatus::Done, "Done"),
            (WorkTaskStatus::Failed, "Stopped with a problem"),
            (WorkTaskStatus::Cancelled, "Cancelled"),
        ] {
            assert_eq!(dispatch_status_label(&status), expected);
            assert_eq!(AppController::dispatch_status_label(&status), expected);
        }
    }

    #[test]
    fn project_name_for_folder_derivation_and_fallback() {
        assert_eq!(
            project_name_for_folder(Path::new(r"C:\repos\MyRepo")),
            "MyRepo"
        );
        assert_eq!(
            project_name_for_folder(Path::new(r"C:\repos\MyRepo\")),
            "MyRepo"
        );
        // A drive root has no file name -> fallback.
        assert_eq!(project_name_for_folder(Path::new(r"C:\")), "Project");
        assert_eq!(project_name_for_folder(Path::new("")), "Project");
    }

    #[test]
    fn strip_verbatim_prefix_handles_drive_unc_and_plain_paths() {
        assert_eq!(
            strip_verbatim_prefix(r"\\?\C:\Users\me\repo"),
            r"C:\Users\me\repo"
        );
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\server\share\repo"),
            r"\\server\share\repo"
        );
        assert_eq!(strip_verbatim_prefix(r"C:\plain\path"), r"C:\plain\path");
        assert_eq!(strip_verbatim_prefix(r"\\server\share"), r"\\server\share");
        assert_eq!(strip_verbatim_prefix("relative/path"), "relative/path");
        assert_eq!(strip_verbatim_prefix(""), "");
    }

    #[test]
    fn create_project_from_folder_in_temp_dir_and_non_dir_rejection() {
        let (tmp, store) = s3b_temp_store();
        let repo = tmp.join("MyRepo");
        std::fs::create_dir_all(&repo).expect("create repo folder");

        let project =
            create_project_from_folder_in(&store, &repo).expect("create project from folder");
        assert_eq!(project.name, "MyRepo");
        assert_eq!(
            project.root_path,
            strip_verbatim_prefix(
                &std::fs::canonicalize(&repo)
                    .expect("canonicalize")
                    .to_string_lossy()
            )
        );
        assert!(
            !project.root_path.starts_with(r"\\?\"),
            "got {:?}",
            project.root_path
        );
        assert_eq!(project.remote_url, None);
        // Not a git repo: branch detection degrades to None, never errors.
        assert_eq!(project.default_branch, None);
        assert!(!project.archived);
        assert!(!project.id.trim().is_empty());
        let persisted = store
            .get_project(&project.id)
            .expect("load project")
            .expect("project persisted");
        assert_eq!(persisted.name, "MyRepo");
        assert_eq!(persisted.root_path, project.root_path);

        // A file (not a folder) and a missing path are both rejected.
        let file = tmp.join("not-a-folder.txt");
        std::fs::write(&file, "x").expect("write file");
        assert_eq!(
            create_project_from_folder_in(&store, &file).unwrap_err(),
            "Please pick a folder."
        );
        assert_eq!(
            create_project_from_folder_in(&store, &tmp.join("missing")).unwrap_err(),
            "Please pick a folder."
        );

        drop(store);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn start_dispatch_validation_errors_and_task_build() {
        // Error path only: nothing is persisted or spawned here.
        assert_eq!(
            validate_dispatch_prompt("").unwrap_err(),
            "Tell Gestu what you'd like done."
        );
        assert_eq!(
            validate_dispatch_prompt("   \n\t ").unwrap_err(),
            "Tell Gestu what you'd like done."
        );
        assert_eq!(
            validate_dispatch_prompt("  fix the bug  "),
            Ok("fix the bug")
        );

        let task =
            build_dispatch_work_task("p1", "  Fix login  ", "  do it  ", Some(SafetyPreset::Safe));
        assert_eq!(task.project_id, "p1");
        assert_eq!(task.title, "Fix login");
        assert_eq!(task.prompt, "do it");
        assert_eq!(task.status, WorkTaskStatus::Queued);
        assert_eq!(task.safety_preset.as_deref(), Some("safe"));
        assert!(!task.id.trim().is_empty());

        let inherited = build_dispatch_work_task("p1", " ", "do it", None);
        assert_eq!(inherited.title, "Dispatch");
        assert_eq!(inherited.safety_preset, None);
    }

    #[test]
    fn awaiting_review_count_empty_db_is_zero_then_counts_seeded_tasks() {
        let (tmp, store) = s3b_temp_store();
        assert_eq!(awaiting_review_count_in(&store), 0);

        let now = Utc::now().timestamp_millis();
        store
            .create_project(&Project {
                id: "p1".into(),
                name: "P1".into(),
                root_path: r"C:\repos\p1".into(),
                remote_url: None,
                default_branch: None,
                created_at: now,
                updated_at: now,
                archived: false,
            })
            .expect("seed project");
        let queued = build_dispatch_work_task("p1", "Later", "prompt", None);
        store.create_work_task(&queued).expect("seed queued task");
        let mut review = build_dispatch_work_task("p1", "Review me", "prompt", None);
        review.status = WorkTaskStatus::AwaitingReview;
        store.create_work_task(&review).expect("seed review task");

        assert_eq!(awaiting_review_count_in(&store), 1);

        drop(store);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn annotation_digest_format_is_exact() {
        let mk = |id: &str, path: Option<&str>, line: Option<i64>, body: &str| ReviewAnnotation {
            id: id.into(),
            work_task_id: "t1".into(),
            path: path.map(str::to_string),
            line,
            side: Some("right".into()),
            body: body.into(),
            resolved: false,
            created_at: 0,
        };
        let anns = vec![
            mk("a1", Some("src/a.rs"), Some(12), "  Fix this  "),
            mk("a2", Some("src/b.rs"), Some(3), "And that"),
            mk("a3", None, None, "General"),
        ];
        assert_eq!(
            annotation_digest(&anns),
            "Please make these changes:\n\n- src/a.rs:12 \u{2014} Fix this\n- src/b.rs:3 \u{2014} And that\n- General"
        );
        assert_eq!(annotation_digest(&[]), "Please make these changes:\n\n");
    }

    #[test]
    fn review_annotation_and_request_changes_validation_in_store() {
        let (tmp, store) = s3b_temp_store();
        let now = Utc::now().timestamp_millis();
        store
            .create_project(&Project {
                id: "p1".into(),
                name: "P1".into(),
                root_path: r"C:\repos\p1".into(),
                remote_url: None,
                default_branch: None,
                created_at: now,
                updated_at: now,
                archived: false,
            })
            .expect("seed project");
        let mut prev =
            build_dispatch_work_task("p1", "Original job", "do it", Some(SafetyPreset::Safe));
        prev.status = WorkTaskStatus::AwaitingReview;
        prev.worktree_id = Some("w1".into());
        prev.conversation_id = Some("c1".into());
        prev.base_sha = Some("abc123".into());
        store.create_work_task(&prev).expect("seed prev task");

        // Empty body and missing task are rejected before any insert.
        assert_eq!(
            add_review_annotation_in(&store, &prev.id, Some("a.rs"), Some(1), Some("right"), "  ")
                .unwrap_err(),
            "Write a note first."
        );
        assert_eq!(
            add_review_annotation_in(&store, "missing", Some("a.rs"), Some(1), Some("right"), "x")
                .unwrap_err(),
            REVIEW_JOB_NOT_FOUND
        );

        // No annotations: request_changes refuses and persists nothing.
        assert_eq!(
            request_changes_in(&store, &prev.id).unwrap_err(),
            "Add at least one note first."
        );
        assert_eq!(store.list_work_tasks("p1", None).unwrap().len(), 1);

        let ann = add_review_annotation_in(
            &store,
            &prev.id,
            Some("src/a.rs"),
            Some(12),
            Some("right"),
            "Fix this",
        )
        .expect("insert annotation");
        let outcome = request_changes_in(&store, &prev.id).expect("request changes");
        let follow = &outcome.followup;
        assert_eq!(follow.title, "Changes requested");
        assert_eq!(follow.project_id, "p1");
        assert_eq!(follow.worktree_id.as_deref(), Some("w1"));
        assert_eq!(follow.conversation_id.as_deref(), Some("c1"));
        assert_eq!(follow.safety_preset.as_deref(), Some("safe"));
        assert_eq!(follow.base_sha.as_deref(), Some("abc123"));
        assert_eq!(follow.status, WorkTaskStatus::Queued);
        assert_eq!(
            follow.prompt,
            "Please make these changes:\n\n- src/a.rs:12 \u{2014} Fix this"
        );
        assert_eq!(outcome.annotation_ids, vec![ann.id.clone()]);

        // The _in seam must NOT consume annotations or flip prev status
        // (the controller does both, after a successful spawn).
        let still = store.list_annotations(&prev.id, false).unwrap();
        assert_eq!(still.len(), 1);
        assert!(!still[0].resolved);
        assert_eq!(
            store.get_work_task(&prev.id).unwrap().unwrap().status,
            WorkTaskStatus::AwaitingReview
        );
        assert_eq!(store.list_work_tasks("p1", None).unwrap().len(), 2);

        // Unresolved-first ordering for the UI list.
        let listed = list_review_annotations_in(&store, &prev.id).expect("list");
        assert_eq!(listed[0].id, ann.id);
        store.resolve_annotation(&ann.id).unwrap();
        let listed = list_review_annotations_in(&store, &prev.id).expect("list");
        assert!(listed[0].resolved, "resolved sorts after unresolved");

        drop(store);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn contained_worktree_path_rejects_outside_root() {
        let tmp = std::env::temp_dir().join(format!("gestu-contain-test-{}", Uuid::new_v4()));
        let root = tmp.join("repo");
        let inside = root.join(".gestu-worktrees").join("job1");
        let outside = tmp.join("elsewhere");
        std::fs::create_dir_all(&inside).expect("create inside worktree");
        std::fs::create_dir_all(&outside).expect("create outside dir");

        let ok = contained_worktree_path(&root, &inside).expect("inside path contained");
        assert_eq!(
            ok,
            std::fs::canonicalize(&inside).expect("canonicalize inside")
        );

        assert_eq!(
            contained_worktree_path(&root, &outside).unwrap_err(),
            REVIEW_SAFE_COPY_WRONG
        );
        // The project root itself (main checkout) is not a safe copy.
        assert_eq!(
            contained_worktree_path(&root, &root).unwrap_err(),
            REVIEW_SAFE_COPY_WRONG
        );
        assert_eq!(
            contained_worktree_path(&root, &tmp.join("missing")).unwrap_err(),
            REVIEW_SAFE_COPY_WRONG
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn contained_save_path_rejects_leaf_symlink() {
        let base = std::env::temp_dir().join(format!("gestu-save-link-{}", uuid::Uuid::new_v4()));
        let root = base.join("root");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let victim = outside.join("victim.txt");
        std::fs::write(&victim, "keep me").unwrap();
        let link = root.join("innocent.txt");
        let made = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                link.to_str().unwrap(),
                victim.to_str().unwrap(),
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !made
            || std::fs::symlink_metadata(&link)
                .map(|m| !m.file_type().is_symlink())
                .unwrap_or(true)
        {
            eprintln!(
                "SKIPPED contained_save_path_rejects_leaf_symlink (cannot create file symlink here)"
            );
            let _ = std::fs::remove_dir_all(&base);
            return;
        }
        let err = contained_save_path(&root, &link).unwrap_err();
        assert!(err.contains("link to somewhere else"), "got: {err}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn contained_save_path_rejects_outside_root() {
        let tmp = std::env::temp_dir().join(format!("gestu-save-contain-{}", Uuid::new_v4()));
        let root = tmp.join("repo");
        let inside = root.join("src");
        let outside = tmp.join("elsewhere");
        std::fs::create_dir_all(&inside).expect("create inside dir");
        std::fs::create_dir_all(&outside).expect("create outside dir");
        std::fs::write(inside.join("a.txt"), "old").expect("seed inside file");

        let ok = contained_save_path(&root, &inside.join("a.txt")).expect("inside contained");
        assert_eq!(
            ok,
            std::fs::canonicalize(&inside)
                .expect("canonicalize inside")
                .join("a.txt")
        );
        // A not-yet-existing file directly under the root is contained
        // (parent exists) — the save creates it.
        let created =
            contained_save_path(&root, &root.join("new.txt")).expect("root file contained");
        assert!(created.ends_with("new.txt"));

        let outside_msg = "That file is outside the workspace \u{2014} nothing was changed.";
        assert_eq!(
            contained_save_path(&root, &outside.join("evil.txt")).unwrap_err(),
            outside_msg
        );
        // Missing parent cannot be canonicalized -> rejected, not created.
        assert_eq!(
            contained_save_path(&root, &root.join("missing").join("a.txt")).unwrap_err(),
            outside_msg
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn compaction_checkpoints_round_trip_to_disk() {
        let tmp = std::env::temp_dir().join(format!("gestu-cp-persist-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        assert!(load_compaction_checkpoints(&tmp).is_empty());

        let cp = gestu_llm::compaction::CompactionCheckpoint {
            first_kept_msg_id: "msg-5739".into(),
            summary_message: Some(ChatMessage {
                id: "compaction-1".into(),
                role: ChatRole::User,
                parts: vec![MessagePart::Text("[Earlier conversation compacted]".into())],
                attachments: Vec::new(),
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: true,
                responses_id: None,
                timestamp_epoch_ms: 0,
                stat: None,
                created_files: Vec::new(),
            }),
            pruned_through_msg_id: Some("msg-7095".into()),
            tool_max_chars: 500,
            strip_reasoning_through_msg_id: None,
            ctx_window: 1_000_000,
            is_local: false,
        };
        let mut map = HashMap::new();
        map.insert("conv-1".to_string(), cp.clone());
        persist_compaction_checkpoints(&tmp, &map);

        let reloaded = load_compaction_checkpoints(&tmp);
        assert_eq!(reloaded.get("conv-1"), Some(&cp));

        // Overwrite with empty map (clearing checkpoint).
        persist_compaction_checkpoints(&tmp, &HashMap::new());
        assert!(load_compaction_checkpoints(&tmp).is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn desktop_control_harness_policy_dry_run_and_desktop_state_footer() {
        // DesktopControl MUST NOT set dry_run=true (only ReadOnly or global dry_run does).
        assert!(!harness_effective_dry_run(
            false,
            HarnessSandboxMode::DesktopControl
        ));
        assert!(harness_effective_dry_run(
            true,
            HarnessSandboxMode::DesktopControl
        ));
        assert!(harness_effective_dry_run(
            false,
            HarnessSandboxMode::ReadOnly
        ));
        assert!(!harness_effective_dry_run(
            false,
            HarnessSandboxMode::WorkspaceWrite
        ));
        assert!(!harness_effective_dry_run(
            false,
            HarnessSandboxMode::FullAccess
        ));

        // DesktopControlHarnessExecutor blocks workspace file writes & shell while allowing desktop_*.
        assert!(DesktopControlHarnessExecutor::is_blocked_tool(
            "execute_shell_command"
        ));
        assert!(DesktopControlHarnessExecutor::is_blocked_tool("fs_write"));
        assert!(DesktopControlHarnessExecutor::is_blocked_tool("apply_patch"));
        assert!(DesktopControlHarnessExecutor::is_blocked_tool("bg_start"));
        assert!(!DesktopControlHarnessExecutor::is_blocked_tool(
            "desktop_observe"
        ));
        assert!(!DesktopControlHarnessExecutor::is_blocked_tool(
            "desktop_act"
        ));
        assert!(!DesktopControlHarnessExecutor::is_blocked_tool(
            "desktop_click"
        ));
        assert!(!DesktopControlHarnessExecutor::is_blocked_tool("fs_read"));
        assert!(!DesktopControlHarnessExecutor::is_blocked_tool("todo_write"));

        // DesktopControlHarnessExecutor exposes the lean desktop harness profile:
        // desktop_observe + desktop_act first, shell/write tools excluded.
        let tmp = std::env::temp_dir().join(format!("gestu-dc-harness-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        let settings = AppSettings::new(Arc::new(gestu_crypto::InMemorySettings::new()));
        let ctx = Arc::new(ToolContext {
            settings: settings.clone(),
            data_dir: tmp.clone(),
            workspace_dir: tmp.clone(),
            conversation_id: Some("conv-dc".into()),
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
        });
        let reg = ToolRegistry::new(ctx, all_builtin_tools());
        let full_count = <ToolRegistry as ToolExecutor>::tool_schemas(&reg).len();
        let exec = DesktopControlHarnessExecutor::new(reg);
        let names: Vec<String> = exec.tool_schemas().into_iter().map(|s| s.name).collect();
        let names_remote: Vec<String> = exec
            .tool_schemas_for(false)
            .into_iter()
            .map(|s| s.name)
            .collect();
        let names_local: Vec<String> = exec
            .tool_schemas_for(true)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, names_remote);
        assert_eq!(names, names_local);
        assert_eq!(
            names.first().map(String::as_str),
            Some("desktop_observe"),
            "desktop_observe must lead DesktopControlHarnessExecutor schemas, got {names:?}"
        );
        assert_eq!(
            names.get(1).map(String::as_str),
            Some("desktop_act"),
            "desktop_act must be second in DesktopControlHarnessExecutor schemas, got {names:?}"
        );
        assert!(
            !names.iter().any(|n| n == "execute_shell_command"),
            "execute_shell_command must be excluded from DesktopControlHarnessExecutor schemas"
        );
        assert!(
            !names.iter().any(|n| n == "fs_write"),
            "fs_write must be excluded from DesktopControlHarnessExecutor schemas"
        );
        assert!(
            names.len() < full_count,
            "DesktopControlHarnessExecutor should stay lean ({} < {})",
            names.len(),
            full_count
        );
        let _ = std::fs::remove_dir_all(&tmp);

        // Compact [Desktop State] footer formatting & user-message tail append.
        let note = format_desktop_state_note("Task Manager", "Taskmgr.exe", false, None);
        assert!(note.starts_with("[Desktop State]\n"));
        assert!(note.contains("Task Manager"));
        assert!(note.contains("Taskmgr.exe"));
        assert!(note.contains("gestu_elevated: false"));

        let elevated_note = format_desktop_state_note("", "explorer.exe", true, None);
        assert!(elevated_note.contains("explorer.exe"));
        assert!(elevated_note.contains("gestu_elevated: true"));

        let with_ext = format_desktop_state_note(
            "Notepad",
            "notepad.exe",
            false,
            Some("External user input interacted with watched window(s): \"Notepad\" (hwnd=0x42). Re-observe before relying on an earlier snapshot."),
        );
        assert!(with_ext.contains("External user input interacted with watched window(s):"));
        assert!(with_ext.contains("Re-observe before relying on an earlier snapshot."));

        let mut msgs = vec![ChatMessage {
            id: "u1".into(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text("Open calculator".into())],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 0,
            stat: None,
            created_files: Vec::new(),
        }];
        append_tail_note_to_last_user(&mut msgs, &note);
        assert!(msgs[0].text().contains("Open calculator"));
        assert!(msgs[0].text().contains("[Desktop State]"));

        assert_eq!(
            extract_desktop_window_hint(r#"{"success":true,"window_title":"Notepad"}"#).as_deref(),
            Some("Notepad")
        );
        assert_eq!(
            extract_desktop_window_hint(r#"{"active_window":{"title":"Settings"}}"#).as_deref(),
            Some("Settings")
        );
    }
}

const HARNESS_RUNTIME_ID: &str = "__gestu_harness__";

fn harness_effective_dry_run(global_dry_run: bool, sandbox: HarnessSandboxMode) -> bool {
    global_dry_run || matches!(sandbox, HarnessSandboxMode::ReadOnly)
}

fn append_tail_note_to_last_user(history: &mut [ChatMessage], tail_note: &str) {
    if tail_note.trim().is_empty() {
        return;
    }
    if let Some(last_user) = history
        .iter_mut()
        .rev()
        .find(|m| m.role == ChatRole::User && !m.status_note)
    {
        if let Some(MessagePart::Text(t)) = last_user
            .parts
            .iter_mut()
            .find(|p| matches!(p, MessagePart::Text(_)))
        {
            t.push_str("\n\n");
            t.push_str(tail_note);
        } else {
            last_user.parts.push(MessagePart::Text(tail_note.to_string()));
        }
    }
}

fn extract_desktop_window_hint(content: &str) -> Option<String> {
    let val = serde_json::from_str::<Value>(content.trim()).ok()?;
    val.get("window_title")
        .or_else(|| val.get("title"))
        .or_else(|| val.get("active_window").and_then(|w| w.get("title")))
        .or_else(|| val.get("window").and_then(|w| w.get("title")))
        .or_else(|| val.get("process_name"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(80).collect())
}

#[cfg(test)]
fn format_desktop_state_note(
    fg_title: &str,
    fg_process: &str,
    gestu_elevated: bool,
    external_activity_notice: Option<&str>,
) -> String {
    gestu_tools::desktop_control::format_desktop_state_note(
        fg_title,
        fg_process,
        gestu_elevated,
        external_activity_notice,
    )
}

#[cfg(windows)]
fn current_process_is_elevated() -> bool {
    use std::sync::OnceLock;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    static CACHED: OnceLock<bool> = OnceLock::new();
    *CACHED.get_or_init(|| unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            tok,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(tok);
        ok && elev.TokenIsElevated != 0
    })
}

#[cfg(not(windows))]
fn current_process_is_elevated() -> bool {
    false
}

#[cfg(windows)]
fn foreground_window_summary() -> (String, String) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
    };
    use windows::core::PWSTR;

    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return (String::new(), String::new());
        }
        let mut title_buf = [0u16; 256];
        let len = GetWindowTextW(hwnd, &mut title_buf);
        let title = if len > 0 {
            String::from_utf16_lossy(&title_buf[..len as usize])
                .trim()
                .chars()
                .take(120)
                .collect::<String>()
        } else {
            String::new()
        };
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let process = if pid != 0
            && let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
        {
            let mut path_buf = [0u16; 512];
            let mut path_len = path_buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(path_buf.as_mut_ptr()),
                &mut path_len,
            )
            .is_ok();
            let _ = CloseHandle(handle);
            if ok && path_len > 0 {
                let full = String::from_utf16_lossy(&path_buf[..path_len as usize]);
                Path::new(&full)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string()
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        (title, process)
    }
}

#[cfg(not(windows))]
fn foreground_window_summary() -> (String, String) {
    (String::new(), String::new())
}

/// Executor wrapper for `HarnessSandboxMode::DesktopControl`.
///
/// Desktop tools (`desktop_*`), browser tools, and read-only tools execute live through normal
/// interactive `ConsentGates` while workspace file mutations and PowerShell stay protected.
struct DesktopControlHarnessExecutor {
    inner: ToolRegistry,
}

impl DesktopControlHarnessExecutor {
    fn new(inner: ToolRegistry) -> Self {
        Self { inner }
    }

    fn is_blocked_tool(name: &str) -> bool {
        let lower = name.trim().to_ascii_lowercase();
        let canonical = gestu_tools::registry::resolve_tool_alias(&lower);
        matches!(
            canonical,
            "execute_shell_command"
                | "bg_start"
                | "bg_stop"
                | "fs_write"
                | "fs_edit"
                | "fs_delete"
                | "fs_mkdir"
                | "fs_move"
                | "apply_patch"
                | "git_add"
                | "git_commit"
                | "git_push"
                | "git_reset"
                | "git_clean"
                | "git_checkout"
                | "doc_create_xlsx"
                | "doc_create_docx"
                | "doc_pdf"
        )
    }
}

impl ToolExecutor for DesktopControlHarnessExecutor {
    fn tool_schemas(&self) -> Vec<gestu_llm::stream::ToolSchema> {
        self.inner
            .desktop_harness_tool_schemas()
            .into_iter()
            .filter(|s| !Self::is_blocked_tool(&s.name))
            .collect()
    }

    fn tool_schemas_for(&self, _is_local: bool) -> Vec<gestu_llm::stream::ToolSchema> {
        self.tool_schemas()
    }

    fn is_write_tool(&self, name: &str) -> bool {
        <ToolRegistry as ToolExecutor>::is_write_tool(&self.inner, name)
    }

    fn execute_tool<'a>(
        &'a self,
        call: &'a ToolCallRecord,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolExecutionOutput> + Send + 'a>> {
        if Self::is_blocked_tool(&call.name) {
            let id = call.id.clone();
            let name = call.name.clone();
            return Box::pin(async move {
                ToolExecutionOutput {
                    tool_call_id: id,
                    tool_name: name.clone(),
                    content: json!({
                        "success": false,
                        "error": format!(
                            "Blocked in Desktop Control mode: '{}' is disabled while workspace files and PowerShell are protected. Use desktop_* tools (desktop_observe, desktop_act, desktop_launch_app, desktop_list_windows, desktop_window, desktop_ui_action) or switch Harness mode to Workspace / Full Access.",
                            name
                        ),
                    })
                    .to_string(),
                    succeeded: false,
                    duration_ms: 0,
                }
            });
        }
        <ToolRegistry as ToolExecutor>::execute_tool(&self.inner, call)
    }
}

#[path = "direct_turn.rs"]
mod direct_turn;
