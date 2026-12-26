use gestu_crypto::{SettingsBatch, SettingsStore};
use serde_json::Value;
use std::sync::Arc;

use crate::models::{
    CanvasBackground, ConversationFolder, LocalEngineLaunchConfig, McpServerConfig, PairedDevice,
    ResponseStat, SafetyPreset, ServiceInstance, SharedFolderConfig, ThemeMode,
};

// Exact storage contract keys from `AppSettings.kt`
pub const KEY_CURRENT_SERVICE_ID: &str = "current_service_id";
pub const KEY_CONFIGURED_SERVICES: &str = "configured_services";
pub const KEY_CURRENT_CONVERSATION_ID: &str = "current_conversation_id";
pub const KEY_PM_CONVERSATION_ID: &str = "pm_conversation_id";
pub const KEY_RELAY_BOT_ALIAS: &str = "relay_bot_alias";
pub const KEY_CONVERSATION_FOLDERS: &str = "conversation_folders";
pub const KEY_THEME_MODE: &str = "theme_mode";
pub const KEY_CANVAS_BACKGROUND: &str = "canvas_background";
pub const KEY_CUSTOM_CANVAS_COLOR_HEX: &str = "custom_canvas_color_hex";
pub const KEY_CUSTOM_THEME_PRIMARY_HEX: &str = "custom_theme_primary_hex";
pub const KEY_CUSTOM_THEME_SECONDARY_HEX: &str = "custom_theme_secondary_hex";
pub const KEY_CUSTOM_THEME_BACKGROUND_HEX: &str = "custom_theme_background_hex";
pub const KEY_UI_SCALE: &str = "ui_scale";
pub const KEY_APP_LANGUAGE: &str = "app_language";

pub const KEY_SOUL: &str = "soul_text";
pub const KEY_MEMORY_ENABLED: &str = "memory_enabled";
pub const KEY_MEMORY_WRITES_ENABLED: &str = "memory_writes_enabled";
pub const KEY_MEMORY_INSTRUCTIONS: &str = "memory_instructions";
pub const KEY_AGENT_MEMORIES: &str = "agent_memories";
pub const KEY_AGENT_EVICTED_MEMORIES: &str = "agent_evicted_memories";
pub const KEY_DAILY_MEMORY_LOG: &str = "daily_memory_log";
pub const KEY_PENDING_MEMORY_CONSENT_QUEUE: &str = "pending_memory_consent_queue";

pub const KEY_LOCAL_ENGINE_LAUNCH_CONFIG: &str = "gestu_local_engine_launch_config_v1";
pub const KEY_BASALT_EXE_PATH: &str = "basalt_exe_path";
pub const KEY_SAFETENSORS_RUNTIME_CMD: &str = "safetensors_runtime_cmd";
pub const KEY_DAILY_FOCUS_ITEMS: &str = "daily_focus_items";
pub const KEY_SAVED_INTERACTIVE_APPS: &str = "gestu_saved_interactive_apps_v1";
pub const KEY_RESPONSE_STATS: &str = "response_stats";
pub const MAX_RESPONSE_STATS: usize = 200;
pub const KEY_LEGACY_PROJECT_CACHE: &str = "desktop_project_memory_v1";
pub const KEY_TOTAL_PRIVACY_MODE: &str = "total_privacy_mode";
pub const KEY_UPDATE_CHECK_ENABLED: &str = "update_check_enabled";
pub const KEY_LAST_UPDATE_CHECK_EPOCH_MS: &str = "last_update_check_epoch_ms";
pub const KEY_DRY_RUN_MODE: &str = "dry_run_mode";
pub const KEY_COMPACTION_MODE: &str = "compaction_mode";
pub const KEY_FIRST_NIGHT_COMPLETED: &str = "first_night_completed";
pub const KEY_FIRST_INSTALL_AT_MS: &str = "first_install_at_ms";
pub const KEY_APP_OPENS: &str = "app_opens";
pub const KEY_SURVEY_PROMPT_STATE: &str = "survey_prompt_state";
pub const KEY_SURVEY_PROMO_CODE: &str = "survey_promo_code";

/// User-configurable compaction aggressiveness preset (matches `CompactionMode.kt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionMode {
    #[default]
    Auto,
    CacheFirst,
    Balanced,
    Aggressive,
}

impl CompactionMode {
    pub fn wire_value(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::CacheFirst => "cache_first",
            Self::Balanced => "balanced",
            Self::Aggressive => "aggressive",
        }
    }

    pub fn from_wire(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cache_first" => Self::CacheFirst,
            "balanced" => Self::Balanced,
            "aggressive" => Self::Aggressive,
            _ => Self::Auto,
        }
    }
}

/// Lifecycle state for the one-time 7-day Free-tier feedback survey prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SurveyPromptState {
    #[default]
    Pending,
    Dismissed,
    Completed,
}

impl SurveyPromptState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Dismissed => "dismissed",
            Self::Completed => "completed",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dismissed" => Self::Dismissed,
            "completed" => Self::Completed,
            _ => Self::Pending,
        }
    }
}

/// Harness execution and sandbox policy persisted under `KEY_HARNESS_SANDBOX_MODE`.
///
/// `DesktopControl` decouples live Windows desktop automation from `ReadOnly`'s blanket
/// `dry_run = true` trap: desktop tools run live through normal interactive consent gates while
/// workspace file mutations and mutating shell remain protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessSandboxMode {
    #[default]
    ReadOnly,
    #[serde(alias = "desktop")]
    DesktopControl,
    #[serde(alias = "workspace")]
    WorkspaceWrite,
    FullAccess,
}

impl HarnessSandboxMode {
    pub const ALL: &'static [Self] = &[
        Self::ReadOnly,
        Self::DesktopControl,
        Self::WorkspaceWrite,
        Self::FullAccess,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "Read-Only",
            Self::DesktopControl => "Desktop Control",
            Self::WorkspaceWrite => "Workspace",
            Self::FullAccess => "Full Access",
        }
    }

    /// S50: stable persisted id (settings key `harness_sandbox_mode`).
    pub fn id(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::DesktopControl => "desktop_control",
            Self::WorkspaceWrite => "workspace_write",
            Self::FullAccess => "full_access",
        }
    }

    /// Unknown/absent ids fall back to ReadOnly (safe first-run default).
    pub fn from_id(id: Option<&str>) -> Self {
        match id.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("desktop_control") | Some("desktop") => Self::DesktopControl,
            Some("workspace_write") | Some("workspace") => Self::WorkspaceWrite,
            Some("full_access") => Self::FullAccess,
            _ => Self::ReadOnly,
        }
    }

    pub fn allows_file_writes(self) -> bool {
        matches!(self, Self::WorkspaceWrite | Self::FullAccess)
    }

    pub fn allows_mutating_shell(self) -> bool {
        matches!(self, Self::WorkspaceWrite | Self::FullAccess)
    }

    pub fn allows_desktop_control(self) -> bool {
        !matches!(self, Self::ReadOnly)
    }

    pub fn is_desktop_control(self) -> bool {
        matches!(self, Self::DesktopControl)
    }
}
pub const KEY_READ_REPLIES_ALOUD: &str = "read_replies_aloud";
pub const KEY_BROWSER_ENGINE: &str = "browser_engine";
pub const KEY_CHROME_DEBUG_PORT: &str = "chrome_debug_port";
pub const KEY_CHROME_EXE_PATH: &str = "chrome_exe_path";
pub const KEY_CHROME_AUTO_LAUNCH: &str = "chrome_auto_launch";
pub const KEY_VISION_SCREENSHOT_MODE: &str = "vision_screenshot_mode";
pub const KEY_TTS_VOICE: &str = "tts_voice";
pub const KEY_TTS_SPEED: &str = "tts_speed";
pub const KEY_TTS_PITCH: &str = "tts_pitch";
pub const KEY_SHERPA_TUNING_PREFIX: &str = "sherpa_tuning_";
pub const KEY_STT_INPUT_DEVICE: &str = "stt_input_device";
pub const KEY_STT_ASR_MODEL: &str = "stt_asr_model";
pub const KEY_STT_PAUSE_TIMEOUT: &str = "stt_pause_timeout";
pub const KEY_DISABLED_SKILLS: &str = "disabled_skills";
pub const KEY_INCLUDE_EXTERNAL_SKILLS: &str = "include_external_skills";
pub const KEY_EMAIL_ACCOUNTS: &str = "email_accounts_v1";

pub const KEY_SCHEDULED_TASKS: &str = "scheduled_tasks";
pub const KEY_SCHEDULING_ENABLED: &str = "scheduling_enabled";
pub const KEY_COMMITMENTS: &str = "commitments";
pub const KEY_COMMITMENTS_ENABLED: &str = "commitments_enabled";

pub const KEY_HEARTBEAT_CONFIG: &str = "heartbeat_config";
pub const KEY_HEARTBEAT_PROMPT: &str = "heartbeat_prompt";
pub const KEY_HEARTBEAT_LOG: &str = "heartbeat_log";
pub const KEY_RUN_LEDGER: &str = "run_ledger";
pub const KEY_TRUST_LEDGER: &str = "trust_ledger_v1";

pub const KEY_MCP_SERVERS: &str = "mcp_servers";
pub const KEY_SHARED_FOLDERS: &str = "shared_folders";
pub const KEY_TOOL_PREFIX: &str = "tool_enabled_";

pub const KEY_DAEMON_ENABLED: &str = "daemon_enabled";
pub const KEY_ROOT_ACCESS_ENABLED: &str = "root_access_enabled";
pub const KEY_UNATTENDED_ROOT_ALLOWED: &str = "unattended_root_allowed";
pub const KEY_ROOT_ALWAYS_ALLOWED_UNTIL: &str = "root_always_allowed_until";
pub const KEY_FULL_ACCESS_MODE: &str = "full_access_mode";
pub const KEY_CONFIRM_DESTRUCTIVE_ACTIONS: &str = "confirm_destructive_actions";
pub const KEY_SAFETY_PRESET: &str = "safety_preset";
pub const KEY_HARNESS_SANDBOX_MODE: &str = "harness_sandbox_mode";
pub const KEY_SHELL_SANDBOX_MODE: &str = "shell_sandbox_mode";
pub const KEY_DISMISSED_TIPS: &str = "dismissed_tips";
pub const KEY_PAIRED_DEVICES: &str = "paired_devices";
pub const KEY_RELAY_PRIVKEY: &str = "relay_identity_privkey";
pub const KEY_RELAY_PAIRING: &str = "relay_pairing";

pub const KEY_SHOW_THINKING_IN_CHAT: &str = "show_thinking_in_chat";
pub const KEY_SHOW_TOOL_RUNS_IN_CHAT: &str = "show_tool_runs_in_chat";
pub const KEY_SHOW_RESPONSE_STATS_IN_CHAT: &str = "show_response_stats_in_chat";

pub const KEY_PRO_ENTITLEMENT: &str = "pro_entitlement";
pub const KEY_PRO_VIRTUAL_KEY: &str = "pro_virtual_key";
pub const KEY_PRO_LICENCE_KEY: &str = "pro_licence_key";
pub const KEY_PRO_PROXY_BASE_URL: &str = "pro_proxy_base_url";
pub const KEY_PRO_DEVICE_ID: &str = "pro_device_id";
pub const KEY_PRO_QUOTA: &str = "pro_quota";
pub const KEY_PRO_LOCAL_LICENCE_KEY: &str = "pro_local_licence_key";
pub const KEY_PRO_LOCAL_LICENCE_ISSUED_AT: &str = "pro_local_licence_issued_at";
pub const KEY_PRO_LIFETIME_UNLOCKED: &str = "pro_lifetime_unlocked";
pub const KEY_FREE_MANAGED_VIRTUAL_KEY: &str = "free_managed_virtual_key";
pub const KEY_FREE_MANAGED_BASE_URL: &str = "free_managed_base_url";
pub const KEY_FREE_MANAGED_INSTANCE_ID: &str = "free_managed_instance_id";
pub const KEY_FREE_MANAGED_QUOTA: &str = "free_managed_quota";
pub const KEY_LIVE_WIRE_TAP_ENABLED: &str = "live_wire_tap_enabled";
pub const KEY_LIVE_WIRE_TAP_ENDPOINT: &str = "live_wire_tap_endpoint";
pub const DEFAULT_LIVE_WIRE_TAP_ENDPOINT: &str = "http://127.0.0.1:8795/tap/ingest";
pub const KEY_WAKE_WORD_ALWAYS_ON: &str = "wake_word_always_on";

pub const DEFAULT_CUSTOM_CANVAS_HEX: &str = "#161821";
pub const DEFAULT_CUSTOM_THEME_PRIMARY_HEX: &str = "#64B2FF";
pub const DEFAULT_CUSTOM_THEME_SECONDARY_HEX: &str = "#7CE8B4";
pub const DEFAULT_CUSTOM_THEME_BACKGROUND_HEX: &str = "#10131A";

pub const DEFAULT_SOUL: &str = "You are Gestu, a thoughtful, privacy-first personal AI assistant running locally on Windows. Be concise, direct, honest, and proactive.";

/// Parse a JSON settings blob, preserving corrupt bytes instead of losing them.
///
/// S23: readers used `serde_json::from_str(&raw).unwrap_or_default()`, so a
/// corrupt value and an absent key both yielded the default — and the next
/// writer then overwrote the corrupt blob with a fresh list, silently
/// destroying every other entry with no evidence kept. This helper keeps the
/// corrupt bytes under `"{key}.corrupt-backup"` (backup-once: an existing
/// backup is never overwritten, so the *first* corrupt value is the evidence
/// retained) and returns `T::default()`.
///
/// Signature choice: the helper takes both a backup getter and a backup
/// writer so the absent-check (backup-once) lives in exactly one place,
/// regardless of whether the caller holds an `AppSettings`, a
/// `SettingsStore`, or another wrapper exposing `get_string`/`put_string`.
/// Callers keep the absent/empty fast path themselves: only call this with a
/// non-empty `raw`, so absent keys never create a backup. The corrupt
/// contents are never logged — only the key names.
pub(crate) fn parse_json_or_backup<T, G, P>(raw: &str, key: &str, get_backup: G, put_backup: P) -> T
where
    T: serde::de::DeserializeOwned + Default,
    G: FnOnce(&str) -> Option<String>,
    P: FnOnce(&str, &str),
{
    match serde_json::from_str::<T>(raw) {
        Ok(value) => value,
        Err(_) => {
            let backup_key = format!("{key}.corrupt-backup");
            if get_backup(&backup_key).is_none() {
                put_backup(&backup_key, raw);
                tracing::warn!(
                    key = %key,
                    backup_key = %backup_key,
                    "corrupt JSON preserved to backup key"
                );
            } else {
                tracing::warn!(
                    key = %key,
                    backup_key = %backup_key,
                    "corrupt JSON found; existing backup key kept (backup-once)"
                );
            }
            T::default()
        }
    }
}

/// One consistent read of a provider, its identity and the current selection.
/// No Debug implementation because this includes credential material.
#[derive(Clone, PartialEq, Eq)]
pub struct InstanceSnapshot {
    id: String,
    records: SettingsBatch,
}

impl InstanceSnapshot {
    fn field(&self, field: &str) -> &str {
        self.records
            .string(&format!("instance_{}_{field}", self.id))
            .unwrap_or_default()
    }

    pub fn api_key(&self) -> &str {
        self.field("api_key")
    }
    pub fn base_url(&self) -> &str {
        self.field("base_url")
    }
    pub fn model_id(&self) -> &str {
        self.field("model_id")
    }
    pub fn custom_model_id(&self) -> &str {
        self.field("custom_model_id")
    }
    pub fn thinking_mode(&self) -> &str {
        self.field("thinking_mode")
    }

    pub fn use_custom_model(&self) -> bool {
        self.records
            .boolean(&format!("instance_{}_use_custom_model", self.id))
            .unwrap_or(false)
    }

    pub fn effective_model_id(&self) -> &str {
        if self.use_custom_model() {
            self.custom_model_id()
        } else {
            self.model_id()
        }
    }

    pub fn enabled(&self) -> bool {
        self.records
            .boolean(&format!("service_instance_enabled_{}", self.id))
            .unwrap_or(true)
    }

    pub fn is_current(&self) -> bool {
        self.records
            .string(KEY_CURRENT_SERVICE_ID)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("openai-compatible")
            == self.id
    }

    fn instances(&self) -> Option<Vec<ServiceInstance>> {
        snapshot_instances(&self.records)
    }

    pub fn matches_instance(&self, instance: &ServiceInstance, staged: bool) -> bool {
        self.id == instance.instance_id
            && self.instances().is_some_and(|rows| {
                let found = rows.iter().find(|row| row.instance_id == self.id);
                if staged {
                    found.is_none()
                } else {
                    found == Some(instance)
                }
            })
    }

    /// Keep a draft across unrelated roster changes. The returned snapshot
    /// still guards the entire latest roster when the editor commits its work.
    pub fn refresh_for_edit(
        &self,
        settings: &AppSettings,
        instance: &ServiceInstance,
        staged: bool,
    ) -> Option<Self> {
        if !self.matches_instance(instance, staged) {
            return None;
        }
        let latest = settings.instance_snapshot(&self.id);
        if self == &latest {
            return Some(latest);
        }
        if !latest.matches_instance(instance, staged) {
            return None;
        }
        // Only the serialized roster may differ. Check selection, credentials
        // and every remaining provider field, including explicit absence.
        let mut expected = self.records.clone();
        match latest.records.string(KEY_CONFIGURED_SERVICES) {
            Some(rows) => expected.put_string(KEY_CONFIGURED_SERVICES, rows),
            None => expected.remove(KEY_CONFIGURED_SERVICES),
        }
        (expected == latest.records).then_some(latest)
    }

    pub fn save(
        &self,
        settings: &AppSettings,
        instance: &ServiceInstance,
        staged: bool,
        api_key: &str,
        model_id: &str,
        base_url: &str,
    ) -> bool {
        if !self.matches_instance(instance, staged) {
            return false;
        }
        let mut changes = SettingsBatch::default();
        let id = &self.id;
        changes.put_string(&format!("instance_{id}_api_key"), api_key);
        changes.put_string(&format!("instance_{id}_model_id"), model_id);
        changes.put_string(&format!("instance_{id}_base_url"), base_url);
        changes.put_bool(&format!("instance_{id}_use_custom_model"), false);
        if staged {
            let Some(mut rows) = self.instances() else {
                return false;
            };
            rows.push(instance.clone());
            let Ok(encoded) = serde_json::to_string(&rows) else {
                return false;
            };
            changes.put_string(KEY_CONFIGURED_SERVICES, &encoded);
            changes.put_string(KEY_CURRENT_SERVICE_ID, id);
            changes.put_bool(&format!("service_instance_enabled_{id}"), true);
        }
        settings.store.commit(&self.records, &changes)
    }
}

pub(crate) fn snapshot_instances(records: &SettingsBatch) -> Option<Vec<ServiceInstance>> {
    let raw = records.string(KEY_CONFIGURED_SERVICES).unwrap_or_default();
    if raw.trim().is_empty() {
        return Some(Vec::new());
    }
    let items = serde_json::from_str::<Vec<Value>>(raw).ok()?;
    Some(decode_instances(items))
}

fn decode_instances(items: Vec<Value>) -> Vec<ServiceInstance> {
    items
        .into_iter()
        .filter_map(|el| match el {
            Value::Object(map) => {
                let instance_id = map.get("instanceId")?.as_str()?.to_string();
                let service_id = map.get("serviceId")?.as_str()?.to_string();
                if instance_id.is_empty() || service_id.is_empty() {
                    None
                } else {
                    Some(ServiceInstance {
                        instance_id,
                        service_id,
                    })
                }
            }
            Value::String(id) if !id.is_empty() => Some(ServiceInstance {
                instance_id: id.clone(),
                service_id: id,
            }),
            _ => None,
        })
        .collect()
}

#[derive(Clone)]
pub struct AppSettings {
    store: Arc<dyn SettingsStore>,
}

impl AppSettings {
    pub fn new(store: Arc<dyn SettingsStore>) -> Self {
        Self { store }
    }

    pub fn raw(&self) -> &dyn SettingsStore {
        self.store.as_ref()
    }

    pub fn get_string(&self, key: &str) -> Option<String> {
        self.store.get_string(key)
    }

    pub fn put_string(&self, key: &str, value: &str) {
        self.store.put_string(key, value);
    }

    pub fn remove(&self, key: &str) {
        self.store.remove(key);
    }

    // --- Active & configured service instances ---
    pub fn current_service_id(&self) -> String {
        self.store
            .get_string(KEY_CURRENT_SERVICE_ID)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "openai-compatible".to_string())
    }

    pub fn set_current_service_id(&self, id: &str) {
        self.store.put_string(KEY_CURRENT_SERVICE_ID, id);
    }

    pub fn configured_service_instances(&self) -> Vec<ServiceInstance> {
        let raw = self
            .store
            .get_string(KEY_CONFIGURED_SERVICES)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        let items: Vec<Value> = parse_json_or_backup(
            &raw,
            KEY_CONFIGURED_SERVICES,
            |k| self.store.get_string(k),
            |k, v| self.store.put_string(k, v),
        );
        decode_instances(items)
    }

    pub fn set_configured_service_instances(&self, instances: &[ServiceInstance]) {
        if let Ok(json) = serde_json::to_string(instances) {
            self.store.put_string(KEY_CONFIGURED_SERVICES, &json);
        }
    }

    pub fn generate_instance_id(&self, service_id: &str) -> String {
        let existing: Vec<String> = self
            .configured_service_instances()
            .into_iter()
            .map(|i| i.instance_id)
            .collect();
        if !existing.iter().any(|id| id == service_id) {
            return service_id.to_string();
        }
        let mut counter = 2usize;
        loop {
            let candidate = format!("{service_id}_{counter}");
            if !existing.iter().any(|id| id == &candidate) {
                return candidate;
            }
            counter += 1;
        }
    }

    pub fn instance_snapshot(&self, id: &str) -> InstanceSnapshot {
        let keys = [
            KEY_CONFIGURED_SERVICES.to_owned(),
            KEY_CURRENT_SERVICE_ID.to_owned(),
            format!("instance_{id}_api_key"),
            format!("instance_{id}_base_url"),
            format!("instance_{id}_model_id"),
            format!("instance_{id}_use_custom_model"),
            format!("instance_{id}_custom_model_id"),
            format!("instance_{id}_thinking_mode"),
            format!("service_instance_enabled_{id}"),
        ];
        InstanceSnapshot {
            id: id.to_owned(),
            records: self.store.snapshot(&keys),
        }
    }

    pub fn instance_api_key(&self, instance_id: &str) -> String {
        self.store
            .get_string(&format!("instance_{instance_id}_api_key"))
            .unwrap_or_default()
    }
    pub fn set_instance_api_key(&self, instance_id: &str, key: &str) {
        self.store
            .put_string(&format!("instance_{instance_id}_api_key"), key);
    }

    pub fn instance_model_id(&self, instance_id: &str) -> String {
        self.store
            .get_string(&format!("instance_{instance_id}_model_id"))
            .unwrap_or_default()
    }
    pub fn set_instance_model_id(&self, instance_id: &str, model_id: &str) {
        self.store
            .put_string(&format!("instance_{instance_id}_model_id"), model_id);
    }

    pub fn instance_use_custom_model(&self, instance_id: &str) -> bool {
        self.store
            .get_bool(&format!("instance_{instance_id}_use_custom_model"))
            .unwrap_or(false)
    }
    pub fn set_instance_use_custom_model(&self, instance_id: &str, enabled: bool) {
        self.store
            .put_bool(&format!("instance_{instance_id}_use_custom_model"), enabled);
    }

    pub fn instance_custom_model_id(&self, instance_id: &str) -> String {
        self.store
            .get_string(&format!("instance_{instance_id}_custom_model_id"))
            .unwrap_or_default()
    }
    pub fn set_instance_custom_model_id(&self, instance_id: &str, model_id: &str) {
        self.store
            .put_string(&format!("instance_{instance_id}_custom_model_id"), model_id);
    }

    pub fn instance_effective_model_id(&self, instance_id: &str) -> String {
        if self.instance_use_custom_model(instance_id) {
            self.instance_custom_model_id(instance_id)
        } else {
            self.instance_model_id(instance_id)
        }
    }

    pub fn instance_base_url(&self, instance_id: &str) -> String {
        self.store
            .get_string(&format!("instance_{instance_id}_base_url"))
            .unwrap_or_default()
    }
    pub fn set_instance_base_url(&self, instance_id: &str, url: &str) {
        self.store
            .put_string(&format!("instance_{instance_id}_base_url"), url);
    }

    pub fn instance_thinking_mode(&self, instance_id: &str) -> String {
        self.store
            .get_string(&format!("instance_{instance_id}_thinking_mode"))
            .unwrap_or_default()
    }
    pub fn set_instance_thinking_mode(&self, instance_id: &str, mode: &str) {
        self.store
            .put_string(&format!("instance_{instance_id}_thinking_mode"), mode);
    }

    pub fn service_instance_enabled(&self, instance_id: &str) -> bool {
        self.store
            .get_bool(&format!("service_instance_enabled_{instance_id}"))
            .unwrap_or(true)
    }
    pub fn set_service_instance_enabled(&self, instance_id: &str, enabled: bool) {
        self.store
            .put_bool(&format!("service_instance_enabled_{instance_id}"), enabled);
    }

    pub fn remove_instance_settings(&self, instance_id: &str) -> bool {
        let snapshot = self.instance_snapshot(instance_id);
        let Some(mut instances) = snapshot.instances() else {
            return false;
        };
        instances.retain(|i| i.instance_id != instance_id);
        let Ok(encoded) = serde_json::to_string(&instances) else {
            return false;
        };
        let mut changes = SettingsBatch::default();
        changes.put_string(KEY_CONFIGURED_SERVICES, &encoded);
        for suffix in [
            "api_key",
            "model_id",
            "base_url",
            "use_custom_model",
            "custom_model_id",
            "thinking_mode",
        ] {
            changes.remove(&format!("instance_{instance_id}_{suffix}"));
        }
        changes.remove(&format!("service_instance_enabled_{instance_id}"));
        self.store.commit(&snapshot.records, &changes)
    }

    // --- Conversations & UI preferences ---
    pub fn current_conversation_id(&self) -> Option<String> {
        self.store
            .get_string(KEY_CURRENT_CONVERSATION_ID)
            .filter(|s| !s.is_empty())
    }
    pub fn set_current_conversation_id(&self, id: &str) {
        self.store.put_string(KEY_CURRENT_CONVERSATION_ID, id);
    }

    /// The dedicated phone PM conversation's id, persisted so renaming that
    /// conversation (from the phone picker) never orphans the PM thread.
    pub fn pm_conversation_id(&self) -> Option<String> {
        self.store
            .get_string(KEY_PM_CONVERSATION_ID)
            .filter(|s| !s.is_empty())
    }
    pub fn set_pm_conversation_id(&self, id: &str) {
        self.store.put_string(KEY_PM_CONVERSATION_ID, id);
    }

    /// This desktop's bot-ingress alias (the `{alias}` segment of the public
    /// hook URL Slack/GitHub post to). Generated once by the relay poller.
    pub fn relay_bot_alias(&self) -> Option<String> {
        self.store
            .get_string(KEY_RELAY_BOT_ALIAS)
            .filter(|s| !s.is_empty())
    }
    pub fn set_relay_bot_alias(&self, id: &str) {
        self.store.put_string(KEY_RELAY_BOT_ALIAS, id);
    }

    pub fn theme_mode(&self) -> ThemeMode {
        self.store
            .get_string(KEY_THEME_MODE)
            .map(|s| ThemeMode::from_name(&s))
            .unwrap_or(ThemeMode::Dark)
    }
    pub fn set_theme_mode(&self, mode: ThemeMode) {
        self.store.put_string(KEY_THEME_MODE, mode.as_name());
    }

    pub fn canvas_background(&self) -> CanvasBackground {
        self.store
            .get_string(KEY_CANVAS_BACKGROUND)
            .map(|s| CanvasBackground::from_name(&s))
            .unwrap_or(CanvasBackground::ThemeDefault)
    }
    pub fn set_canvas_background(&self, bg: CanvasBackground) {
        self.store.put_string(KEY_CANVAS_BACKGROUND, bg.as_name());
    }

    pub fn custom_canvas_color_hex(&self) -> String {
        self.store
            .get_string(KEY_CUSTOM_CANVAS_COLOR_HEX)
            .unwrap_or_else(|| DEFAULT_CUSTOM_CANVAS_HEX.to_string())
    }
    pub fn set_custom_canvas_color_hex(&self, hex: &str) {
        self.store.put_string(KEY_CUSTOM_CANVAS_COLOR_HEX, hex);
    }

    pub fn custom_theme_primary_hex(&self) -> String {
        self.store
            .get_string(KEY_CUSTOM_THEME_PRIMARY_HEX)
            .unwrap_or_else(|| DEFAULT_CUSTOM_THEME_PRIMARY_HEX.to_string())
    }
    pub fn set_custom_theme_primary_hex(&self, hex: &str) {
        self.store.put_string(KEY_CUSTOM_THEME_PRIMARY_HEX, hex);
    }

    pub fn custom_theme_secondary_hex(&self) -> String {
        self.store
            .get_string(KEY_CUSTOM_THEME_SECONDARY_HEX)
            .unwrap_or_else(|| DEFAULT_CUSTOM_THEME_SECONDARY_HEX.to_string())
    }
    pub fn set_custom_theme_secondary_hex(&self, hex: &str) {
        self.store.put_string(KEY_CUSTOM_THEME_SECONDARY_HEX, hex);
    }

    pub fn custom_theme_background_hex(&self) -> String {
        self.store
            .get_string(KEY_CUSTOM_THEME_BACKGROUND_HEX)
            .unwrap_or_else(|| DEFAULT_CUSTOM_THEME_BACKGROUND_HEX.to_string())
    }
    pub fn set_custom_theme_background_hex(&self, hex: &str) {
        self.store.put_string(KEY_CUSTOM_THEME_BACKGROUND_HEX, hex);
    }

    pub fn ui_scale(&self) -> f32 {
        self.store
            .get_float(KEY_UI_SCALE)
            .unwrap_or(1.0)
            .clamp(0.85, 1.40)
    }
    pub fn set_ui_scale(&self, scale: f32) {
        self.store.put_float(KEY_UI_SCALE, scale.clamp(0.85, 1.40));
    }

    /// Whether the model may draw its own SVG illustrations (Android's "Vector art"; on by default).
    pub fn vector_art_enabled(&self) -> bool {
        self.store.get_bool("vector_art_enabled").unwrap_or(true)
    }
    pub fn set_vector_art_enabled(&self, enabled: bool) {
        self.store.put_bool("vector_art_enabled", enabled);
    }

    pub fn show_thinking_in_chat(&self) -> bool {
        self.store
            .get_bool(KEY_SHOW_THINKING_IN_CHAT)
            .unwrap_or(true)
    }
    pub fn set_show_thinking_in_chat(&self, show: bool) {
        self.store.put_bool(KEY_SHOW_THINKING_IN_CHAT, show);
    }

    pub fn show_tool_runs_in_chat(&self) -> bool {
        self.store
            .get_bool(KEY_SHOW_TOOL_RUNS_IN_CHAT)
            .unwrap_or(true)
    }
    pub fn set_show_tool_runs_in_chat(&self, show: bool) {
        self.store.put_bool(KEY_SHOW_TOOL_RUNS_IN_CHAT, show);
    }

    pub fn show_response_stats_in_chat(&self) -> bool {
        self.store
            .get_bool(KEY_SHOW_RESPONSE_STATS_IN_CHAT)
            .unwrap_or(true)
    }
    pub fn set_show_response_stats_in_chat(&self, show: bool) {
        self.store.put_bool(KEY_SHOW_RESPONSE_STATS_IN_CHAT, show);
    }

    // --- Soul, Memory, Scheduling, Commitments ---
    pub fn soul_text(&self) -> String {
        self.store
            .get_string(KEY_SOUL)
            .unwrap_or_else(|| DEFAULT_SOUL.to_string())
    }
    pub fn set_soul_text(&self, soul: &str) {
        self.store.put_string(KEY_SOUL, soul);
    }

    pub fn is_memory_enabled(&self) -> bool {
        self.store.get_bool(KEY_MEMORY_ENABLED).unwrap_or(true)
    }
    pub fn set_memory_enabled(&self, enabled: bool) {
        self.store.put_bool(KEY_MEMORY_ENABLED, enabled);
    }

    /// Raw persisted value of the memory-creation toggle (independent of master `memory_enabled`).
    pub fn raw_memory_writes_enabled(&self) -> bool {
        self.store
            .get_bool(KEY_MEMORY_WRITES_ENABLED)
            .unwrap_or(true)
    }

    /// Whether Gestu is allowed to create, update, log, reinforce, forget, or promote memories.
    /// Turning this off pauses all memory writes (including in Turbo / Full Access mode) while
    /// keeping existing saved memories readable when master `memory_enabled` is on.
    pub fn is_memory_writes_enabled(&self) -> bool {
        self.is_memory_enabled() && self.raw_memory_writes_enabled()
    }
    pub fn set_memory_writes_enabled(&self, enabled: bool) {
        self.store.put_bool(KEY_MEMORY_WRITES_ENABLED, enabled);
    }

    pub fn memory_instructions(&self) -> String {
        self.store
            .get_string(KEY_MEMORY_INSTRUCTIONS)
            .unwrap_or_default()
    }
    pub fn set_memory_instructions(&self, text: &str) {
        self.store.put_string(KEY_MEMORY_INSTRUCTIONS, text);
    }

    pub fn is_scheduling_enabled(&self) -> bool {
        self.store.get_bool(KEY_SCHEDULING_ENABLED).unwrap_or(true)
    }
    pub fn set_scheduling_enabled(&self, enabled: bool) {
        self.store.put_bool(KEY_SCHEDULING_ENABLED, enabled);
    }

    pub fn is_commitments_enabled(&self) -> bool {
        self.store.get_bool(KEY_COMMITMENTS_ENABLED).unwrap_or(true)
    }
    pub fn set_commitments_enabled(&self, enabled: bool) {
        self.store.put_bool(KEY_COMMITMENTS_ENABLED, enabled);
    }

    // --- Tools, Shared Folders, Security, Daemon ---
    pub fn is_tool_enabled(&self, tool_id: &str, default_enabled: bool) -> bool {
        self.store
            .get_bool(&format!("{KEY_TOOL_PREFIX}{tool_id}"))
            .unwrap_or(default_enabled)
    }
    pub fn set_tool_enabled(&self, tool_id: &str, enabled: bool) {
        self.store
            .put_bool(&format!("{KEY_TOOL_PREFIX}{tool_id}"), enabled);
    }

    pub fn shared_folders(&self) -> Vec<SharedFolderConfig> {
        let raw = self
            .store
            .get_string(KEY_SHARED_FOLDERS)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_SHARED_FOLDERS,
            |k| self.store.get_string(k),
            |k, v| self.store.put_string(k, v),
        )
    }
    pub fn set_shared_folders(&self, folders: &[SharedFolderConfig]) {
        if let Ok(json) = serde_json::to_string(folders) {
            self.store.put_string(KEY_SHARED_FOLDERS, &json);
        }
    }

    pub fn mcp_servers(&self) -> Vec<McpServerConfig> {
        let raw = self.store.get_string(KEY_MCP_SERVERS).unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_MCP_SERVERS,
            |k| self.store.get_string(k),
            |k, v| self.store.put_string(k, v),
        )
    }
    pub fn set_mcp_servers(&self, servers: &[McpServerConfig]) {
        if let Ok(json) = serde_json::to_string(servers) {
            self.store.put_string(KEY_MCP_SERVERS, &json);
        }
    }

    // --- S8b: paired mobile devices (token hashes only, never tokens) ---
    pub fn paired_devices(&self) -> Vec<PairedDevice> {
        let raw = self
            .store
            .get_string(KEY_PAIRED_DEVICES)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_PAIRED_DEVICES,
            |k| self.store.get_string(k),
            |k, v| self.store.put_string(k, v),
        )
    }
    pub fn set_paired_devices(&self, devices: &[PairedDevice]) {
        if let Ok(json) = serde_json::to_string(devices) {
            self.store.put_string(KEY_PAIRED_DEVICES, &json);
        }
    }
    pub fn add_paired_device(&self, name: &str, token_hash: &str) -> PairedDevice {
        self.add_paired_device_with_transport(name, token_hash, "lan")
    }

    pub fn add_paired_device_with_transport(
        &self,
        name: &str,
        token_hash: &str,
        transport: &str,
    ) -> PairedDevice {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let device = PairedDevice {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.trim().to_string(),
            token_hash: token_hash.to_string(),
            created_at_epoch_ms: now_ms,
            transport: transport.to_string(),
            // S23: newly paired tokens expire after TOKEN_LIFETIME_MS
            // (see models.rs for why 90d). Existing devices keep
            // `None` (never expires) via serde default.
            expires_at_epoch_ms: Some(now_ms + crate::models::TOKEN_LIFETIME_MS),
        };
        let mut devices = self.paired_devices();
        devices.push(device.clone());
        self.set_paired_devices(&devices);
        device
    }
    pub fn revoke_paired_device(&self, device_id: &str) -> bool {
        let devices = self.paired_devices();
        let kept: Vec<PairedDevice> = devices
            .iter()
            .filter(|d| d.id != device_id)
            .cloned()
            .collect();
        if kept.len() == devices.len() {
            return false;
        }
        self.set_paired_devices(&kept);
        true
    }
    pub fn find_paired_device_by_token_hash(&self, token_hash: &str) -> Option<PairedDevice> {
        self.paired_devices()
            .into_iter()
            .find(|d| d.token_hash == token_hash)
    }

    // --- S16: relay identity + pairing (secret in DPAPI store) ---
    pub fn relay_privkey(&self) -> Option<String> {
        let raw = self.store.get_string(KEY_RELAY_PRIVKEY)?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
    pub fn set_relay_privkey(&self, hex_key: &str) {
        self.store.put_string(KEY_RELAY_PRIVKEY, hex_key);
    }
    pub fn relay_pairing(&self) -> Option<crate::models::RelayPairing> {
        let raw = self.store.get_string(KEY_RELAY_PAIRING)?;
        if raw.trim().is_empty() {
            return None;
        }
        parse_json_or_backup(
            &raw,
            KEY_RELAY_PAIRING,
            |k| self.store.get_string(k),
            |k, v| self.store.put_string(k, v),
        )
    }
    pub fn set_relay_pairing(&self, pairing: &crate::models::RelayPairing) {
        if let Ok(json) = serde_json::to_string(pairing) {
            self.store.put_string(KEY_RELAY_PAIRING, &json);
        }
    }
    pub fn clear_relay_pairing(&self) {
        self.store.put_string(KEY_RELAY_PAIRING, "");
    }

    pub fn is_daemon_enabled(&self) -> bool {
        self.store.get_bool(KEY_DAEMON_ENABLED).unwrap_or(false)
    }
    pub fn set_daemon_enabled(&self, enabled: bool) {
        self.store.put_bool(KEY_DAEMON_ENABLED, enabled);
    }

    pub fn is_root_access_enabled(&self) -> bool {
        self.store
            .get_bool(KEY_ROOT_ACCESS_ENABLED)
            .unwrap_or(false)
    }
    pub fn set_root_access_enabled(&self, enabled: bool) {
        self.store.put_bool(KEY_ROOT_ACCESS_ENABLED, enabled);
    }

    pub fn is_unattended_root_allowed(&self) -> bool {
        self.store
            .get_bool(KEY_UNATTENDED_ROOT_ALLOWED)
            .unwrap_or(false)
    }

    pub fn unattended_shell_enabled(&self) -> bool {
        self.is_root_access_enabled() && self.is_unattended_root_allowed()
    }
    pub fn set_unattended_root_allowed(&self, allowed: bool) {
        self.store.put_bool(KEY_UNATTENDED_ROOT_ALLOWED, allowed);
    }

    pub fn root_always_allowed_until(&self) -> i64 {
        self.store
            .get_long(KEY_ROOT_ALWAYS_ALLOWED_UNTIL)
            .unwrap_or(0)
    }
    pub fn set_root_always_allowed_until(&self, epoch_ms: i64) {
        self.store.put_long(KEY_ROOT_ALWAYS_ALLOWED_UNTIL, epoch_ms);
    }

    pub fn is_full_access_mode(&self) -> bool {
        self.store.get_bool(KEY_FULL_ACCESS_MODE).unwrap_or(false)
    }
    pub fn set_full_access_mode(&self, enabled: bool) {
        self.store.put_bool(KEY_FULL_ACCESS_MODE, enabled);
    }

    pub fn confirm_destructive_actions(&self) -> bool {
        self.store
            .get_bool(KEY_CONFIRM_DESTRUCTIVE_ACTIONS)
            .unwrap_or(true)
    }
    pub fn set_confirm_destructive_actions(&self, enabled: bool) {
        self.store
            .put_bool(KEY_CONFIRM_DESTRUCTIVE_ACTIONS, enabled);
    }

    // --- Language Layer: Safety Preset & Dismissed Tips ---
    // NOTE: `safety_preset` is the new user-facing contract; the legacy
    // `full_access_mode` bool above is left untouched for the coordinator
    // to reconcile in S2.
    pub fn safety_preset(&self) -> SafetyPreset {
        self.store
            .get_string(KEY_SAFETY_PRESET)
            .map(|s| SafetyPreset::from_name(&s))
            .unwrap_or(SafetyPreset::Safe)
    }
    pub fn set_safety_preset(&self, preset: SafetyPreset) {
        self.store.put_string(KEY_SAFETY_PRESET, preset.id());
    }

    /// S50: persisted harness sandbox mode id. New installs default to
    /// "read_only" (Read-Only first run); the app maps ids via
    /// `HarnessSandboxMode::from_id`.
    pub fn harness_sandbox_mode_id(&self) -> String {
        self.store
            .get_string(KEY_HARNESS_SANDBOX_MODE)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "read_only".to_string())
    }
    pub fn set_harness_sandbox_mode_id(&self, id: &str) {
        self.store.put_string(KEY_HARNESS_SANDBOX_MODE, id);
    }

    pub fn harness_sandbox_mode(&self) -> HarnessSandboxMode {
        HarnessSandboxMode::from_id(self.store.get_string(KEY_HARNESS_SANDBOX_MODE).as_deref())
    }
    pub fn set_harness_sandbox_mode(&self, mode: HarnessSandboxMode) {
        self.set_harness_sandbox_mode_id(mode.id());
    }

    /// Kernel-enforced Windows shell sandbox mode for `execute_shell_command`:
    /// `"auto"` (default: AppContainer workspace-write unless FullAccess),
    /// `"workspace_write"` (AppContainer confined to workspace, network blocked),
    /// `"read_only"` (Restricted Low-Integrity token, zero writes anywhere),
    /// or `"off"` (unsandboxed host shell, still Job-Object tracked).
    pub fn shell_sandbox_mode(&self) -> String {
        self.store
            .get_string(KEY_SHELL_SANDBOX_MODE)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| matches!(s.as_str(), "auto" | "workspace_write" | "read_only" | "off"))
            .unwrap_or_else(|| "auto".to_string())
    }
    pub fn set_shell_sandbox_mode(&self, mode: &str) {
        let normalized = match mode.trim().to_ascii_lowercase().as_str() {
            "workspace_write" | "workspace-write" => "workspace_write",
            "read_only" | "read-only" => "read_only",
            "off" | "none" | "unsandboxed" => "off",
            _ => "auto",
        };
        self.store.put_string(KEY_SHELL_SANDBOX_MODE, normalized);
    }

    pub fn dismissed_tips(&self) -> Vec<String> {
        let raw = self
            .store
            .get_string(KEY_DISMISSED_TIPS)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_DISMISSED_TIPS,
            |k| self.store.get_string(k),
            |k, v| self.store.put_string(k, v),
        )
    }

    pub fn set_dismissed_tips(&self, ids: &[String]) {
        if let Ok(json) = serde_json::to_string(ids) {
            self.store.put_string(KEY_DISMISSED_TIPS, &json);
        }
    }

    pub fn is_tip_dismissed(&self, tip_id: &str) -> bool {
        let id = tip_id.trim();
        !id.is_empty() && self.dismissed_tips().iter().any(|t| t == id)
    }

    /// Records `tip_id` as dismissed. Idempotent; blank ids are ignored.
    pub fn dismiss_tip(&self, tip_id: &str) {
        let id = tip_id.trim();
        if id.is_empty() {
            return;
        }
        let mut tips = self.dismissed_tips();
        if !tips.iter().any(|t| t == id) {
            tips.push(id.to_string());
            self.set_dismissed_tips(&tips);
        }
    }

    // --- Pro / Licensing ---
    pub fn pro_device_id(&self) -> String {
        if let Some(existing) = self.store.get_string(KEY_PRO_DEVICE_ID)
            && !existing.trim().is_empty()
        {
            return existing;
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        self.store.put_string(KEY_PRO_DEVICE_ID, &id);
        id
    }

    // --- Conversation Folders ---
    pub fn folders(&self) -> Vec<ConversationFolder> {
        let raw = self
            .store
            .get_string(KEY_CONVERSATION_FOLDERS)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_CONVERSATION_FOLDERS,
            |k| self.store.get_string(k),
            |k, v| self.store.put_string(k, v),
        )
    }

    pub fn set_folders(&self, folders: &[ConversationFolder]) {
        if let Ok(json) = serde_json::to_string(folders) {
            self.store.put_string(KEY_CONVERSATION_FOLDERS, &json);
        }
    }

    pub fn upsert_folder(&self, folder: ConversationFolder) {
        let mut list = self.folders();
        if let Some(existing) = list.iter_mut().find(|f| f.id == folder.id) {
            *existing = folder;
        } else {
            list.push(folder);
        }
        self.set_folders(&list);
    }

    pub fn delete_folder(&self, folder_id: &str) -> bool {
        let mut list = self.folders();
        let before = list.len();
        list.retain(|f| f.id != folder_id);
        if list.len() != before {
            self.set_folders(&list);
            true
        } else {
            false
        }
    }

    // --- Local GGUF Engine Launch Config ---
    pub fn local_engine_launch_config(&self) -> LocalEngineLaunchConfig {
        let raw = self
            .store
            .get_string(KEY_LOCAL_ENGINE_LAUNCH_CONFIG)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return LocalEngineLaunchConfig::default();
        }
        let parsed: LocalEngineLaunchConfig = parse_json_or_backup(
            &raw,
            KEY_LOCAL_ENGINE_LAUNCH_CONFIG,
            |k| self.store.get_string(k),
            |k, v| self.store.put_string(k, v),
        );
        parsed.normalized()
    }

    pub fn set_local_engine_launch_config(
        &self,
        config: &LocalEngineLaunchConfig,
    ) -> LocalEngineLaunchConfig {
        let normalized = config.normalized();
        if let Ok(json) = serde_json::to_string(&normalized) {
            self.store.put_string(KEY_LOCAL_ENGINE_LAUNCH_CONFIG, &json);
        }
        normalized
    }

    pub fn reset_local_engine_launch_config(&self) {
        self.store.remove(KEY_LOCAL_ENGINE_LAUNCH_CONFIG);
    }

    // --- Privacy, Dry-Run, Voice/TTS, Onboarding & Convenience Helpers ---
    pub fn total_privacy_mode(&self) -> bool {
        self.store.get_bool(KEY_TOTAL_PRIVACY_MODE).unwrap_or(false)
    }
    pub fn set_total_privacy_mode(&self, enabled: bool) {
        self.store.put_bool(KEY_TOTAL_PRIVACY_MODE, enabled);
    }

    /// Opt-in silent update checks (default OFF: no network on first run).
    pub fn update_check_enabled(&self) -> bool {
        self.store
            .get_bool(KEY_UPDATE_CHECK_ENABLED)
            .unwrap_or(false)
    }
    pub fn set_update_check_enabled(&self, enabled: bool) {
        self.store.put_bool(KEY_UPDATE_CHECK_ENABLED, enabled);
    }

    pub fn last_update_check_epoch_ms(&self) -> i64 {
        self.store
            .get_long(KEY_LAST_UPDATE_CHECK_EPOCH_MS)
            .unwrap_or(0)
    }
    pub fn set_last_update_check_epoch_ms(&self, epoch_ms: i64) {
        self.store
            .put_long(KEY_LAST_UPDATE_CHECK_EPOCH_MS, epoch_ms);
    }

    pub fn dry_run_mode(&self) -> bool {
        self.store.get_bool(KEY_DRY_RUN_MODE).unwrap_or(false)
    }
    pub fn set_dry_run_mode(&self, enabled: bool) {
        self.store.put_bool(KEY_DRY_RUN_MODE, enabled);
    }

    pub fn compaction_mode(&self) -> CompactionMode {
        self.store
            .get_string(KEY_COMPACTION_MODE)
            .map(|v| CompactionMode::from_wire(&v))
            .unwrap_or_default()
    }
    pub fn set_compaction_mode(&self, mode: CompactionMode) {
        self.store
            .put_string(KEY_COMPACTION_MODE, mode.wire_value());
    }

    pub fn first_night_completed(&self) -> bool {
        self.store
            .get_bool(KEY_FIRST_NIGHT_COMPLETED)
            .unwrap_or(false)
    }
    pub fn set_first_night_completed(&self, completed: bool) {
        self.store.put_bool(KEY_FIRST_NIGHT_COMPLETED, completed);
    }

    /// Epoch milliseconds when this installation was first opened (or `None` before recorded).
    pub fn first_install_at_ms(&self) -> Option<i64> {
        self.store
            .get_long(KEY_FIRST_INSTALL_AT_MS)
            .filter(|&v| v > 0)
    }
    pub fn set_first_install_at_ms(&self, epoch_ms: i64) {
        self.store
            .put_long(KEY_FIRST_INSTALL_AT_MS, epoch_ms.max(0));
    }

    /// Number of desktop UI launches recorded for this installation.
    pub fn app_opens(&self) -> i64 {
        self.store.get_long(KEY_APP_OPENS).unwrap_or(0).max(0)
    }
    pub fn set_app_opens(&self, count: i64) {
        self.store.put_long(KEY_APP_OPENS, count.max(0));
    }

    /// Initializes `first_install_at_ms` on first open and increments `app_opens`.
    pub fn record_app_open(&self, now_ms: i64) -> i64 {
        if self.first_install_at_ms().is_none() && now_ms > 0 {
            self.set_first_install_at_ms(now_ms);
        }
        let next = self.app_opens().saturating_add(1);
        self.set_app_opens(next);
        next
    }

    /// Persisted prompt lifecycle (`pending | dismissed | completed`).
    pub fn survey_prompt_state(&self) -> SurveyPromptState {
        self.store
            .get_string(KEY_SURVEY_PROMPT_STATE)
            .as_deref()
            .map(SurveyPromptState::from_str_lossy)
            .unwrap_or(SurveyPromptState::Pending)
    }
    pub fn set_survey_prompt_state(&self, state: SurveyPromptState) {
        self.store
            .put_string(KEY_SURVEY_PROMPT_STATE, state.as_str());
    }

    /// Single-use coupon code issued after completing the feedback survey.
    pub fn survey_promo_code(&self) -> Option<String> {
        self.store
            .get_string(KEY_SURVEY_PROMO_CODE)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
    pub fn set_survey_promo_code(&self, code: Option<&str>) {
        match code.map(str::trim).filter(|s| !s.is_empty()) {
            Some(trimmed) => self.store.put_string(KEY_SURVEY_PROMO_CODE, trimmed),
            None => self.store.remove(KEY_SURVEY_PROMO_CODE),
        }
    }

    pub fn read_replies_aloud(&self) -> bool {
        self.store.get_bool(KEY_READ_REPLIES_ALOUD).unwrap_or(false)
    }
    pub fn set_read_replies_aloud(&self, enabled: bool) {
        self.store.put_bool(KEY_READ_REPLIES_ALOUD, enabled);
    }

    /// Active browser automation backend: `"webview2"` (built-in) or `"chrome_cdp"` (Google Chrome Debug Mode).
    pub fn browser_engine(&self) -> String {
        match self
            .store
            .get_string(KEY_BROWSER_ENGINE)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "chrome_cdp" | "chrome" | "cdp" => "chrome_cdp".to_string(),
            _ => "webview2".to_string(),
        }
    }
    pub fn set_browser_engine(&self, engine: &str) {
        let norm = if matches!(
            engine.trim().to_ascii_lowercase().as_str(),
            "chrome_cdp" | "chrome" | "cdp"
        ) {
            "chrome_cdp"
        } else {
            "webview2"
        };
        self.store.put_string(KEY_BROWSER_ENGINE, norm);
    }

    pub fn chrome_debug_port(&self) -> u16 {
        let raw = self.store.get_int(KEY_CHROME_DEBUG_PORT).unwrap_or(9222);
        raw.clamp(1024, 65535) as u16
    }
    pub fn set_chrome_debug_port(&self, port: u16) {
        self.store
            .put_int(KEY_CHROME_DEBUG_PORT, (port as i32).clamp(1024, 65535));
    }

    pub fn chrome_exe_path(&self) -> String {
        self.store
            .get_string(KEY_CHROME_EXE_PATH)
            .unwrap_or_default()
            .trim()
            .to_string()
    }
    pub fn set_chrome_exe_path(&self, path: &str) {
        self.store.put_string(KEY_CHROME_EXE_PATH, path.trim());
    }

    pub fn chrome_auto_launch(&self) -> bool {
        self.store.get_bool(KEY_CHROME_AUTO_LAUNCH).unwrap_or(true)
    }
    pub fn set_chrome_auto_launch(&self, enabled: bool) {
        self.store.put_bool(KEY_CHROME_AUTO_LAUNCH, enabled);
    }

    /// Whether sanitized live turn telemetry is streamed to Context Mind (`POST /tap/ingest`).
    /// Also enabled when `GESTU_LIVE_WIRE_TAP=1` is set in the environment.
    pub fn live_wire_tap_enabled(&self) -> bool {
        if std::env::var("GESTU_LIVE_WIRE_TAP")
            .ok()
            .as_deref()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
        {
            return true;
        }
        self.store
            .get_bool(KEY_LIVE_WIRE_TAP_ENABLED)
            .unwrap_or(false)
    }
    pub fn set_live_wire_tap_enabled(&self, enabled: bool) {
        self.store.put_bool(KEY_LIVE_WIRE_TAP_ENABLED, enabled);
    }

    /// Target URL for Context Mind's `/tap/ingest` endpoint (defaults to `http://127.0.0.1:8795/tap/ingest`).
    pub fn live_wire_tap_endpoint(&self) -> String {
        if let Ok(env_url) = std::env::var("GESTU_LIVE_WIRE_TAP_ENDPOINT")
            && !env_url.trim().is_empty()
        {
            return env_url.trim().to_string();
        }
        self.store
            .get_string(KEY_LIVE_WIRE_TAP_ENDPOINT)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_LIVE_WIRE_TAP_ENDPOINT.to_string())
    }
    pub fn set_live_wire_tap_endpoint(&self, url: &str) {
        let trimmed = url.trim();
        let value = if trimmed.is_empty() {
            DEFAULT_LIVE_WIRE_TAP_ENDPOINT
        } else {
            trimmed
        };
        self.store.put_string(KEY_LIVE_WIRE_TAP_ENDPOINT, value);
    }

    /// Whether local hotword listening ("Hey Gestu", "Hey Agent", "Hey G", "One more thing")
    /// automatically runs in standby whenever Gestu is open and the speech pack is installed.
    pub fn wake_word_always_on(&self) -> bool {
        self.store.get_bool(KEY_WAKE_WORD_ALWAYS_ON).unwrap_or(true)
    }
    pub fn set_wake_word_always_on(&self, enabled: bool) {
        self.store.put_bool(KEY_WAKE_WORD_ALWAYS_ON, enabled);
    }

    pub fn live_observation(&self) -> bool {
        self.store.get_bool("live_observation").unwrap_or(false)
    }
    pub fn set_live_observation(&self, enabled: bool) {
        self.store.put_bool("live_observation", enabled);
    }

    /// Vision screenshot sizing preset for full-viewport browser/desktop captures:
    /// `"eco"` (1280px, Q82 — lower vision token cost while keeping UI readable),
    /// `"compact"` (1920px, Q86 — default native 1080p first-pass clarity for small digits/UI,
    /// while bounding 4K displays cleanly to 1920px),
    /// `"hd"` (2560px, Q90 — native 1440p / high-detail 4K overview).
    /// Zoomed region crops always retain crisp Hi-DPI resolution.
    pub fn vision_screenshot_mode(&self) -> String {
        match self
            .store
            .get_string(KEY_VISION_SCREENSHOT_MODE)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "eco" => "eco".to_string(),
            "hd" => "hd".to_string(),
            _ => "compact".to_string(),
        }
    }

    pub fn set_vision_screenshot_mode(&self, mode: &str) {
        let norm = match mode.trim().to_ascii_lowercase().as_str() {
            "eco" => "eco",
            "hd" => "hd",
            _ => "compact",
        };
        self.store.put_string(KEY_VISION_SCREENSHOT_MODE, norm);
    }

    /// Returns `(max_overview_dimension_px, jpeg_quality)` for the active vision screenshot preset.
    pub fn vision_overview_spec(&self) -> (u32, u8) {
        match self.vision_screenshot_mode().as_str() {
            "eco" => (1280, 82),
            "hd" => (2560, 90),
            _ => (1920, 86),
        }
    }

    pub fn tts_voice(&self) -> String {
        self.store.get_string(KEY_TTS_VOICE).unwrap_or_default()
    }
    pub fn set_tts_voice(&self, voice: &str) {
        self.store.put_string(KEY_TTS_VOICE, voice);
    }

    pub fn tts_speed(&self) -> f32 {
        self.store
            .get_float(KEY_TTS_SPEED)
            .unwrap_or(1.0)
            .clamp(0.5, 2.0)
    }
    pub fn set_tts_speed(&self, speed: f32) {
        self.store.put_float(KEY_TTS_SPEED, speed.clamp(0.5, 2.0));
    }

    pub fn tts_pitch(&self) -> f32 {
        self.store
            .get_float(KEY_TTS_PITCH)
            .unwrap_or(1.0)
            .clamp(0.5, 2.0)
    }
    pub fn set_tts_pitch(&self, pitch: f32) {
        self.store.put_float(KEY_TTS_PITCH, pitch.clamp(0.5, 2.0));
    }

    pub fn sherpa_tuning_raw(&self, voice_id: &str) -> Option<String> {
        let key = format!("{KEY_SHERPA_TUNING_PREFIX}{voice_id}");
        self.store.get_string(&key)
    }

    pub fn set_sherpa_tuning_raw(&self, voice_id: &str, encoded: &str) {
        let key = format!("{KEY_SHERPA_TUNING_PREFIX}{voice_id}");
        self.store.put_string(&key, encoded);
    }

    pub fn clear_sherpa_tuning(&self, voice_id: &str) {
        let key = format!("{KEY_SHERPA_TUNING_PREFIX}{voice_id}");
        self.store.remove(&key);
    }

    pub fn stt_input_device(&self) -> String {
        self.store
            .get_string(KEY_STT_INPUT_DEVICE)
            .unwrap_or_default()
    }
    pub fn set_stt_input_device(&self, device: &str) {
        self.store.put_string(KEY_STT_INPUT_DEVICE, device.trim());
    }

    pub fn stt_asr_model(&self) -> String {
        let raw = self.store.get_string(KEY_STT_ASR_MODEL).unwrap_or_default();
        if raw.trim().is_empty() {
            "whisper-base.en".to_string()
        } else {
            raw
        }
    }
    pub fn set_stt_asr_model(&self, model_id: &str) {
        self.store.put_string(KEY_STT_ASR_MODEL, model_id.trim());
    }

    pub fn stt_pause_timeout(&self) -> f32 {
        self.pause_for_mode(false)
    }
    pub fn pause_for_mode(&self, conversational: bool) -> f32 {
        self.store
            .get_float(KEY_STT_PAUSE_TIMEOUT)
            .unwrap_or(if conversational { 1.0 } else { 1.6 })
            .clamp(0.7, 3.5)
    }
    pub fn set_stt_pause_timeout(&self, secs: f32) {
        self.store
            .put_float(KEY_STT_PAUSE_TIMEOUT, secs.clamp(0.7, 3.5));
    }

    pub fn custom_canvas_hex(&self) -> String {
        self.custom_canvas_color_hex()
    }
    pub fn set_custom_canvas_hex(&self, hex: &str) {
        self.set_custom_canvas_color_hex(hex);
    }

    /// Returns the primary shared folder (index 0), if any.
    pub fn shared_folders_primary(&self) -> Option<SharedFolderConfig> {
        self.shared_folders().into_iter().next()
    }

    /// Moves the shared folder matching `path` (case-insensitive on Windows) to index 0 (primary).
    /// Returns `true` if a matching folder was found and promoted.
    pub fn promote_shared_folder_primary(&self, path: &str) -> bool {
        let mut folders = self.shared_folders();
        let norm_target = path.trim().trim_end_matches(['\\', '/']);
        let pos = folders.iter().position(|f| {
            let norm = f.path.trim().trim_end_matches(['\\', '/']);
            if cfg!(windows) {
                norm.eq_ignore_ascii_case(norm_target)
            } else {
                norm == norm_target
            }
        });
        let Some(idx) = pos else {
            return false;
        };
        if idx > 0 {
            let promoted = folders.remove(idx);
            folders.insert(0, promoted);
            self.set_shared_folders(&folders);
        }
        true
    }

    // --- Episodic Daily Memory Log & Consent Queue Raw JSON ---
    pub fn daily_memory_log_json(&self) -> String {
        self.store
            .get_string(KEY_DAILY_MEMORY_LOG)
            .unwrap_or_default()
    }
    pub fn set_daily_memory_log_json(&self, json: &str) {
        self.store.put_string(KEY_DAILY_MEMORY_LOG, json);
    }

    pub fn pending_memory_consent_queue_json(&self) -> String {
        self.store
            .get_string(KEY_PENDING_MEMORY_CONSENT_QUEUE)
            .unwrap_or_default()
    }
    pub fn set_pending_memory_consent_queue_json(&self, json: &str) {
        self.store
            .put_string(KEY_PENDING_MEMORY_CONSENT_QUEUE, json);
    }

    // --- Skills enable/disable ---
    pub fn disabled_skills(&self) -> Vec<String> {
        let raw = self
            .store
            .get_string(KEY_DISABLED_SKILLS)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_DISABLED_SKILLS,
            |k| self.store.get_string(k),
            |k, v| self.store.put_string(k, v),
        )
    }

    pub fn set_disabled_skills(&self, ids: &[String]) {
        if let Ok(json) = serde_json::to_string(ids) {
            self.store.put_string(KEY_DISABLED_SKILLS, &json);
        }
    }

    pub fn is_skill_enabled(&self, skill_id: &str) -> bool {
        let norm = skill_id.trim().to_ascii_lowercase();
        !self
            .disabled_skills()
            .iter()
            .any(|id| id.eq_ignore_ascii_case(&norm))
    }

    pub fn set_skill_enabled(&self, skill_id: &str, enabled: bool) {
        let norm = skill_id.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return;
        }
        let mut disabled = self.disabled_skills();
        disabled.retain(|id| !id.eq_ignore_ascii_case(&norm));
        if !enabled {
            disabled.push(norm);
        }
        self.set_disabled_skills(&disabled);
    }

    /// Whether to scan external agent skill directories (`~/.claude/skills` and `~/.agents/skills`)
    /// alongside Gestu's own bundled, local, and workspace skills. Defaults to `false` to prevent
    /// unrelated third-party CLI skills from bloating Gestu's system prompt.
    pub fn include_external_skills(&self) -> bool {
        self.store
            .get_bool(KEY_INCLUDE_EXTERNAL_SKILLS)
            .unwrap_or(false)
    }

    pub fn set_include_external_skills(&self, enabled: bool) {
        self.store.put_bool(KEY_INCLUDE_EXTERNAL_SKILLS, enabled);
    }

    // --- Encrypted Email Accounts JSON ---
    pub fn email_accounts_json(&self) -> String {
        self.store
            .get_string(KEY_EMAIL_ACCOUNTS)
            .unwrap_or_default()
    }

    pub fn set_email_accounts_json(&self, json: &str) {
        self.store.put_string(KEY_EMAIL_ACCOUNTS, json);
    }

    // --- Response Stats Ring Buffer (cap 200, newest-first) ---
    pub fn response_stats(&self) -> Vec<ResponseStat> {
        let raw = self
            .store
            .get_string(KEY_RESPONSE_STATS)
            .unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_RESPONSE_STATS,
            |k| self.store.get_string(k),
            |k, v| self.store.put_string(k, v),
        )
    }

    pub fn append_response_stat(&self, stat: ResponseStat) {
        let mut stats = self.response_stats();
        stats.insert(0, stat);
        stats.truncate(MAX_RESPONSE_STATS);
        if let Ok(json) = serde_json::to_string(&stats) {
            self.store.put_string(KEY_RESPONSE_STATS, &json);
        }
    }

    pub fn clear_response_stats(&self) {
        self.store.remove(KEY_RESPONSE_STATS);
    }

    // --- Additional Local Runtime Paths (Basalt / Adamant & SafeTensors) ---
    pub fn basalt_exe_path(&self) -> String {
        self.store
            .get_string(KEY_BASALT_EXE_PATH)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    pub fn set_basalt_exe_path(&self, path: &str) {
        self.store.put_string(KEY_BASALT_EXE_PATH, path.trim());
    }

    pub fn safetensors_runtime_cmd(&self) -> String {
        self.store
            .get_string(KEY_SAFETENSORS_RUNTIME_CMD)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    pub fn set_safetensors_runtime_cmd(&self, cmd: &str) {
        self.store
            .put_string(KEY_SAFETENSORS_RUNTIME_CMD, cmd.trim());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;

    fn test_settings() -> AppSettings {
        AppSettings::new(Arc::new(InMemorySettings::new()))
    }

    #[test]
    fn relay_pairing_round_trip_and_clear() {
        let s = test_settings();
        assert!(s.relay_pairing().is_none());
        assert!(s.relay_privkey().is_none());
        s.set_relay_privkey("ab12");
        assert_eq!(s.relay_privkey().as_deref(), Some("ab12"));
        let pairing = crate::models::RelayPairing {
            device_id: "dev-1".into(),
            secret: "sekret".into(),
            phone_pubkey_b64: "pk".into(),
            phone_name: "Pixel".into(),
        };
        s.set_relay_pairing(&pairing);
        assert_eq!(s.relay_pairing(), Some(pairing));
        s.clear_relay_pairing();
        assert!(s.relay_pairing().is_none());
        // PairedDevice transport defaults to lan for old JSON payloads.
        let old: PairedDevice =
            serde_json::from_str(r#"{"id":"d1","name":"P","tokenHash":"h","createdAtEpochMs":5}"#)
                .unwrap();
        assert_eq!(old.transport, "lan");
    }

    #[test]
    fn add_paired_device_stamps_90_day_expiry() {
        let s = test_settings();
        let d = s.add_paired_device_with_transport("Pixel", "hash1", "lan");
        assert_eq!(
            d.expires_at_epoch_ms,
            Some(d.created_at_epoch_ms + crate::models::TOKEN_LIFETIME_MS)
        );
        // Persisted + found by token hash with the expiry intact.
        let found = s.find_paired_device_by_token_hash("hash1").expect("found");
        assert_eq!(found.expires_at_epoch_ms, d.expires_at_epoch_ms);
    }

    #[test]
    fn paired_devices_round_trip_find_and_revoke() {
        let s = test_settings();
        assert!(s.paired_devices().is_empty());
        let d1 = s.add_paired_device("Pixel", "hash1");
        let d2 = s.add_paired_device("Tablet", "hash2");
        assert_eq!(s.paired_devices().len(), 2);
        assert_eq!(
            s.find_paired_device_by_token_hash("hash2").map(|d| d.id),
            Some(d2.id.clone())
        );
        assert!(s.find_paired_device_by_token_hash("nope").is_none());
        assert!(s.revoke_paired_device(&d1.id));
        assert!(!s.revoke_paired_device(&d1.id));
        let left = s.paired_devices();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, d2.id);
        assert_eq!(left[0].name, "Tablet");
        assert_eq!(left[0].token_hash, "hash2");
    }

    #[test]
    fn update_check_keys_default_off_and_zero_then_round_trip() {
        let settings = test_settings();
        assert!(!settings.update_check_enabled());
        assert_eq!(settings.last_update_check_epoch_ms(), 0);
        settings.set_update_check_enabled(true);
        settings.set_last_update_check_epoch_ms(1_700_000_000_123);
        assert!(settings.update_check_enabled());
        assert_eq!(settings.last_update_check_epoch_ms(), 1_700_000_000_123);
        settings.set_update_check_enabled(false);
        assert!(!settings.update_check_enabled());
    }

    #[test]
    fn safety_preset_defaults_to_safe_when_unset() {
        assert_eq!(test_settings().safety_preset(), SafetyPreset::Safe);
    }

    #[test]
    fn harness_sandbox_mode_defaults_read_only_and_round_trips() {
        let settings = test_settings();
        assert_eq!(settings.harness_sandbox_mode_id(), "read_only");
        assert_eq!(settings.harness_sandbox_mode(), HarnessSandboxMode::ReadOnly);

        for mode in HarnessSandboxMode::ALL.iter().copied() {
            settings.set_harness_sandbox_mode(mode);
            assert_eq!(settings.harness_sandbox_mode(), mode);
            assert_eq!(settings.harness_sandbox_mode_id(), mode.id());
            assert_eq!(HarnessSandboxMode::from_id(Some(mode.id())), mode);
            let encoded = serde_json::to_string(&mode).unwrap();
            let decoded: HarnessSandboxMode = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, mode);
        }

        // Explicit DesktopControl metadata, alias, and policy checks.
        assert_eq!(HarnessSandboxMode::DesktopControl.id(), "desktop_control");
        assert_eq!(
            HarnessSandboxMode::DesktopControl.label(),
            "Desktop Control"
        );
        assert_eq!(
            HarnessSandboxMode::from_id(Some("desktop_control")),
            HarnessSandboxMode::DesktopControl
        );
        assert_eq!(
            HarnessSandboxMode::from_id(Some("desktop")),
            HarnessSandboxMode::DesktopControl
        );
        assert_eq!(
            serde_json::from_str::<HarnessSandboxMode>("\"desktop_control\"").unwrap(),
            HarnessSandboxMode::DesktopControl
        );
        assert_eq!(
            serde_json::from_str::<HarnessSandboxMode>("\"desktop\"").unwrap(),
            HarnessSandboxMode::DesktopControl
        );
        assert!(HarnessSandboxMode::DesktopControl.is_desktop_control());
        assert!(HarnessSandboxMode::DesktopControl.allows_desktop_control());
        assert!(!HarnessSandboxMode::DesktopControl.allows_file_writes());
        assert!(!HarnessSandboxMode::DesktopControl.allows_mutating_shell());
        assert!(!HarnessSandboxMode::ReadOnly.allows_desktop_control());

        // Legacy string compatibility & unknown fallback.
        assert_eq!(
            HarnessSandboxMode::from_id(Some("workspace")),
            HarnessSandboxMode::WorkspaceWrite
        );
        assert_eq!(
            serde_json::from_str::<HarnessSandboxMode>("\"workspace\"").unwrap(),
            HarnessSandboxMode::WorkspaceWrite
        );
        assert_eq!(
            HarnessSandboxMode::from_id(Some("unknown_mode")),
            HarnessSandboxMode::ReadOnly
        );
        assert_eq!(HarnessSandboxMode::from_id(None), HarnessSandboxMode::ReadOnly);

        settings.set_harness_sandbox_mode_id("workspace_write");
        assert_eq!(settings.harness_sandbox_mode_id(), "workspace_write");
        assert_eq!(
            settings.harness_sandbox_mode(),
            HarnessSandboxMode::WorkspaceWrite
        );
    }

    #[test]
    fn safety_preset_round_trips_and_stores_snake_case_id() {
        let settings = test_settings();
        for preset in SafetyPreset::ALL.iter().copied() {
            settings.set_safety_preset(preset);
            assert_eq!(settings.safety_preset(), preset);
            assert_eq!(
                settings.get_string(KEY_SAFETY_PRESET).as_deref(),
                Some(preset.id())
            );
        }
    }

    #[test]
    fn safety_preset_corrupt_value_falls_back_to_safe() {
        let settings = test_settings();
        settings.put_string(KEY_SAFETY_PRESET, "not-a-preset!!");
        assert_eq!(settings.safety_preset(), SafetyPreset::Safe);
        settings.put_string(KEY_SAFETY_PRESET, "");
        assert_eq!(settings.safety_preset(), SafetyPreset::Safe);
        settings.put_string(KEY_SAFETY_PRESET, "{\"preset\":123}");
        assert_eq!(settings.safety_preset(), SafetyPreset::Safe);
    }

    #[test]
    fn dismissed_tips_default_empty_and_round_trip() {
        let settings = test_settings();
        assert!(settings.dismissed_tips().is_empty());
        assert!(!settings.is_tip_dismissed("tip-1"));

        settings.dismiss_tip("tip-1");
        settings.dismiss_tip("tip-2");
        assert_eq!(
            settings.dismissed_tips(),
            vec!["tip-1".to_string(), "tip-2".to_string()]
        );
        assert!(settings.is_tip_dismissed("tip-1"));
        assert!(settings.is_tip_dismissed("tip-2"));
        assert!(!settings.is_tip_dismissed("tip-3"));
    }

    #[test]
    fn dismissed_tips_dismiss_is_idempotent_and_ignores_blank() {
        let settings = test_settings();
        settings.dismiss_tip("tip-1");
        settings.dismiss_tip("tip-1");
        settings.dismiss_tip("  tip-1  ");
        settings.dismiss_tip("");
        settings.dismiss_tip("   ");
        assert_eq!(settings.dismissed_tips(), vec!["tip-1".to_string()]);
        assert!(!settings.is_tip_dismissed(""));
    }

    #[test]
    fn dismissed_tips_corrupt_value_reads_as_empty() {
        let settings = test_settings();
        settings.put_string(KEY_DISMISSED_TIPS, "not json!!");
        assert!(settings.dismissed_tips().is_empty());
        assert!(!settings.is_tip_dismissed("tip-1"));

        settings.put_string(KEY_DISMISSED_TIPS, "{\"tip\":1}");
        assert!(settings.dismissed_tips().is_empty());

        settings.put_string(KEY_DISMISSED_TIPS, "[1,2,3]");
        assert!(settings.dismissed_tips().is_empty());

        // Dismissing after corruption overwrites with a clean list.
        settings.dismiss_tip("tip-9");
        assert_eq!(settings.dismissed_tips(), vec!["tip-9".to_string()]);
    }

    fn backup_key(key: &str) -> String {
        format!("{key}.corrupt-backup")
    }

    #[test]
    fn corrupt_json_is_backed_up_once_and_absent_or_valid_write_no_backup() {
        let settings = test_settings();
        let backup = backup_key(KEY_PAIRED_DEVICES);

        // (d) Absent key: default, no backup created.
        assert!(settings.paired_devices().is_empty());
        assert_eq!(settings.get_string(&backup), None);

        // (c) Valid value: parses, no backup created.
        settings.add_paired_device("Pixel", "hash1");
        assert_eq!(settings.paired_devices().len(), 1);
        assert_eq!(settings.get_string(&backup), None);

        // (a) Corrupt value: reader returns default, backup holds exact bytes.
        settings.put_string(KEY_PAIRED_DEVICES, "not json!!");
        assert!(settings.paired_devices().is_empty());
        assert_eq!(settings.get_string(&backup).as_deref(), Some("not json!!"));

        // The next writer still overwrites the main key with a fresh list,
        // but the corrupt bytes survive under the backup key.
        settings.add_paired_device("Tablet", "hash2");
        assert_eq!(settings.paired_devices().len(), 1);
        assert_eq!(settings.get_string(&backup).as_deref(), Some("not json!!"));

        // (b) A second, different corrupt value must not overwrite the backup.
        settings.put_string(KEY_PAIRED_DEVICES, "different-corrupt{{");
        assert!(settings.paired_devices().is_empty());
        assert_eq!(settings.get_string(&backup).as_deref(), Some("not json!!"));
    }

    #[test]
    fn parse_json_or_backup_helper_backup_once_semantics() {
        use std::cell::RefCell;
        use std::collections::HashMap;

        let store: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
        let get = |k: &str| store.borrow().get(k).cloned();
        let parse = |raw: &str| {
            parse_json_or_backup::<Vec<String>, _, _>(
                raw,
                "some_key",
                |k| get(k),
                |k, v| {
                    store.borrow_mut().insert(k.to_string(), v.to_string());
                },
            )
        };

        // Valid value parses and writes no backup.
        assert_eq!(parse(r#"["a"]"#), vec!["a".to_string()]);
        assert!(store.borrow().get("some_key.corrupt-backup").is_none());

        // Corrupt value returns default and backs up the exact bytes.
        assert!(parse("bogus!!").is_empty());
        assert_eq!(
            store
                .borrow()
                .get("some_key.corrupt-backup")
                .map(String::as_str),
            Some("bogus!!")
        );

        // A second corrupt value leaves the first backup untouched.
        assert!(parse("bogus-2").is_empty());
        assert_eq!(
            store
                .borrow()
                .get("some_key.corrupt-backup")
                .map(String::as_str),
            Some("bogus!!")
        );
    }

    #[test]
    fn sherpa_voice_tuning_and_stt_accuracy_settings_persist_and_clamp() {
        let store = Arc::new(gestu_crypto::InMemorySettings::new());
        let settings = AppSettings::new(store);

        // Per-voice Sherpa tuning storage & reset
        assert_eq!(settings.sherpa_tuning_raw("kokoro-multi-lang-v1_0"), None);
        settings.set_sherpa_tuning_raw("kokoro-multi-lang-v1_0", "0.667,0.800,1.250");
        assert_eq!(
            settings
                .sherpa_tuning_raw("kokoro-multi-lang-v1_0")
                .as_deref(),
            Some("0.667,0.800,1.250")
        );
        settings.clear_sherpa_tuning("kokoro-multi-lang-v1_0");
        assert_eq!(settings.sherpa_tuning_raw("kokoro-multi-lang-v1_0"), None);

        // STT input device, ASR model, and pause timeout defaults + clamping
        assert_eq!(settings.stt_input_device(), "");
        assert_eq!(settings.stt_asr_model(), "whisper-base.en");
        assert!((settings.stt_pause_timeout() - 1.6).abs() < 1e-4);

        settings.set_stt_input_device("  PRO X 2 LIGHTSPEED  ");
        assert_eq!(settings.stt_input_device(), "PRO X 2 LIGHTSPEED");

        settings.set_stt_asr_model("parakeet-tdt-0.6b-v2");
        assert_eq!(settings.stt_asr_model(), "parakeet-tdt-0.6b-v2");

        assert_eq!(settings.pause_for_mode(true), 1.0);
        settings.set_stt_pause_timeout(1.6);
        assert_eq!(settings.pause_for_mode(true), 1.6);
        settings.set_stt_pause_timeout(0.1);
        assert!((settings.stt_pause_timeout() - 0.7).abs() < 1e-4);
        settings.set_stt_pause_timeout(9.9);
        assert!((settings.stt_pause_timeout() - 3.5).abs() < 1e-4);
        settings.set_stt_pause_timeout(2.2);
        assert!((settings.stt_pause_timeout() - 2.2).abs() < 1e-4);
    }

    #[test]
    fn survey_tracking_and_state_persist_cleanly() {
        let store = Arc::new(gestu_crypto::InMemorySettings::new());
        let settings = AppSettings::new(store);

        assert_eq!(settings.first_install_at_ms(), None);
        assert_eq!(settings.app_opens(), 0);
        assert_eq!(settings.survey_prompt_state(), SurveyPromptState::Pending);
        assert_eq!(settings.survey_promo_code(), None);

        assert_eq!(settings.record_app_open(1_700_000_000_000), 1);
        assert_eq!(settings.first_install_at_ms(), Some(1_700_000_000_000));
        assert_eq!(settings.app_opens(), 1);

        // Second open preserves original first_install_at_ms and increments count.
        assert_eq!(settings.record_app_open(1_700_700_000_000), 2);
        assert_eq!(settings.first_install_at_ms(), Some(1_700_000_000_000));
        assert_eq!(settings.app_opens(), 2);

        settings.set_survey_prompt_state(SurveyPromptState::Dismissed);
        assert_eq!(settings.survey_prompt_state(), SurveyPromptState::Dismissed);
        assert_eq!(
            settings.get_string(KEY_SURVEY_PROMPT_STATE).as_deref(),
            Some("dismissed")
        );

        settings.set_survey_prompt_state(SurveyPromptState::Completed);
        assert_eq!(settings.survey_prompt_state(), SurveyPromptState::Completed);
        assert_eq!(
            settings.get_string(KEY_SURVEY_PROMPT_STATE).as_deref(),
            Some("completed")
        );

        settings.set_survey_promo_code(Some("  GESTU10-AB12CD  "));
        assert_eq!(
            settings.survey_promo_code().as_deref(),
            Some("GESTU10-AB12CD")
        );
        settings.set_survey_promo_code(Some("   "));
        assert_eq!(settings.survey_promo_code(), None);

        // Unknown raw strings fall back to Pending.
        settings.put_string(KEY_SURVEY_PROMPT_STATE, "unexpected");
        assert_eq!(settings.survey_prompt_state(), SurveyPromptState::Pending);
    }

    #[test]
    fn vision_overview_spec_preserves_full_hd_by_default_and_maps_all_modes() {
        let settings = test_settings();
        assert_eq!(settings.vision_screenshot_mode(), "compact");
        assert_eq!(settings.vision_overview_spec(), (1920, 86));

        settings.set_vision_screenshot_mode("eco");
        assert_eq!(settings.vision_overview_spec(), (1280, 82));

        settings.set_vision_screenshot_mode("hd");
        assert_eq!(settings.vision_overview_spec(), (2560, 90));

        settings.set_vision_screenshot_mode("unknown-mode");
        assert_eq!(settings.vision_screenshot_mode(), "compact");
        assert_eq!(settings.vision_overview_spec(), (1920, 86));
    }
}
