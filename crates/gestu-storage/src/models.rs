use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    #[serde(default)]
    pub data: String,
    pub mime_type: String,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub uri: Option<String>,
    #[serde(default)]
    pub size_bytes: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallRecord {
    pub id: String,
    pub name: String,
    pub arguments: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responses_reasoning_items: Option<Vec<serde_json::Map<String, Value>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSubmission {
    pub source_content: String,
    #[serde(default)]
    pub values: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressed_event: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResponseStat {
    #[serde(default)]
    pub service_id: String,
    #[serde(default)]
    pub model_id: String,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub timestamp_epoch_ms: i64,
    #[serde(default)]
    pub cache_hit_tokens: i64,
    #[serde(default)]
    pub cache_miss_tokens: i64,
    #[serde(default)]
    pub context_tokens_used: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_second: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedFile {
    pub path: String,
    #[serde(default)]
    pub size_bytes: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalLine {
    pub text: String,
    #[serde(default)]
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedMessage {
    pub id: String,
    pub role: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_submission: Option<UiSubmission>,
    #[serde(default)]
    pub is_thinking: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_duration_ms: Option<i64>,
    #[serde(default)]
    pub timestamp_epoch_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responses_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stat: Option<ResponseStat>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created_files: Vec<CreatedFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_images: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub story_notes: Option<Value>,
    // Legacy single-file read compatibility
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatRole {
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MessagePart {
    Text(String),
    Reasoning(String),
    ToolCall {
        id: String,
        name: String,
        arguments: String,
        thought_signature: Option<String>,
        responses_reasoning_items: Option<Vec<serde_json::Map<String, Value>>>,
    },
    ToolResult {
        tool_call_id: Option<String>,
        tool_name: Option<String>,
        content: String,
        duration_ms: Option<i64>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    pub role: ChatRole,
    pub parts: Vec<MessagePart>,
    pub attachments: Vec<Attachment>,
    pub ui_submission: Option<UiSubmission>,
    pub pending: bool,
    pub fallback_service_name: Option<String>,
    pub status_note: bool,
    pub responses_id: Option<String>,
    pub timestamp_epoch_ms: i64,
    pub stat: Option<ResponseStat>,
    pub created_files: Vec<CreatedFile>,
}

impl ChatMessage {
    pub fn text(&self) -> String {
        let mut out = String::new();
        for part in &self.parts {
            if let MessagePart::Text(t) = part {
                out.push_str(t);
            }
        }
        out
    }

    pub fn reasoning(&self) -> Option<String> {
        let mut out = String::new();
        for part in &self.parts {
            if let MessagePart::Reasoning(t) = part {
                out.push_str(t);
            }
        }
        if out.is_empty() { None } else { Some(out) }
    }

    pub fn tool_calls(&self) -> Vec<&MessagePart> {
        self.parts
            .iter()
            .filter(|p| matches!(p, MessagePart::ToolCall { .. }))
            .collect()
    }

    #[allow(clippy::type_complexity)]
    pub fn tool_result(&self) -> Option<(&Option<String>, &Option<String>, &str, Option<i64>)> {
        for part in &self.parts {
            if let MessagePart::ToolResult {
                tool_call_id,
                tool_name,
                content,
                duration_ms,
            } = part
            {
                return Some((tool_call_id, tool_name, content.as_str(), *duration_ms));
            }
        }
        None
    }

    pub fn is_thinking_only(&self) -> bool {
        self.role == ChatRole::Assistant && self.text().is_empty() && self.reasoning().is_some()
    }

    pub fn to_persisted(&self) -> PersistedMessage {
        let role = match self.role {
            ChatRole::User => "user",
            ChatRole::Assistant => "assistant",
            ChatRole::Tool => "tool",
        }
        .to_string();

        let reasoning = self.reasoning();
        let is_thinking_only = self.is_thinking_only();
        let content = if self.role == ChatRole::Tool {
            self.tool_result()
                .map(|(_, _, c, _)| c.to_string())
                .unwrap_or_default()
        } else if is_thinking_only {
            reasoning.clone().unwrap_or_default()
        } else {
            self.text()
        };

        let tool_calls = self
            .parts
            .iter()
            .filter_map(|p| match p {
                MessagePart::ToolCall {
                    id,
                    name,
                    arguments,
                    thought_signature,
                    responses_reasoning_items,
                } => Some(ToolCallRecord {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                    thought_signature: thought_signature.clone(),
                    responses_reasoning_items: responses_reasoning_items.clone(),
                }),
                _ => None,
            })
            .collect();

        let (tool_call_id, tool_name, tool_duration_ms) = self
            .tool_result()
            .map(|(cid, name, _, dur)| (cid.clone(), name.clone(), dur))
            .unwrap_or((None, None, None));

        PersistedMessage {
            id: self.id.clone(),
            role,
            content,
            attachments: self.attachments.clone(),
            ui_submission: self.ui_submission.clone(),
            is_thinking: is_thinking_only,
            reasoning_content: reasoning,
            tool_calls,
            tool_call_id,
            tool_name,
            tool_duration_ms,
            timestamp_epoch_ms: self.timestamp_epoch_ms,
            responses_id: self.responses_id.clone(),
            stat: self.stat.clone(),
            created_files: self.created_files.clone(),
            generated_images: Vec::new(),
            story_notes: None,
            mime_type: None,
            data: None,
            file_name: None,
        }
    }
}

impl PersistedMessage {
    pub fn to_chat_message(&self) -> ChatMessage {
        let attachments = if !self.attachments.is_empty() {
            self.attachments.clone()
        } else if let (Some(data), Some(mime)) = (&self.data, &self.mime_type) {
            vec![Attachment {
                data: data.clone(),
                mime_type: mime.clone(),
                file_name: self.file_name.clone(),
                uri: None,
                size_bytes: 0,
            }]
        } else {
            Vec::new()
        };

        let mut parts = Vec::new();
        if self.role == "tool" {
            parts.push(MessagePart::ToolResult {
                tool_call_id: self.tool_call_id.clone(),
                tool_name: self.tool_name.clone(),
                content: self.content.clone(),
                duration_ms: self.tool_duration_ms,
            });
        } else {
            let content_is_reasoning = self.is_thinking && !self.content.is_empty();
            if content_is_reasoning {
                parts.push(MessagePart::Reasoning(self.content.clone()));
            } else if !self.content.is_empty() {
                parts.push(MessagePart::Text(self.content.clone()));
            }
            if let Some(rc) = &self.reasoning_content
                && !rc.is_empty()
                && (!content_is_reasoning || rc != &self.content)
            {
                parts.push(MessagePart::Reasoning(rc.clone()));
            }
            for call in &self.tool_calls {
                parts.push(MessagePart::ToolCall {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                    thought_signature: call.thought_signature.clone(),
                    responses_reasoning_items: call.responses_reasoning_items.clone(),
                });
            }
        }

        ChatMessage {
            id: self.id.clone(),
            role: match self.role.as_str() {
                "user" => ChatRole::User,
                "tool" => ChatRole::Tool,
                _ => ChatRole::Assistant,
            },
            parts,
            attachments,
            ui_submission: self.ui_submission.clone(),
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: self.responses_id.clone(),
            timestamp_epoch_ms: self.timestamp_epoch_ms,
            stat: self.stat.clone(),
            created_files: self.created_files.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    pub id: String,
    pub messages: Vec<PersistedMessage>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default = "default_conversation_type")]
    pub r#type: String,
    #[serde(default)]
    pub shell_transcript: Vec<TerminalLine>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub pinned_notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_task_id: Option<String>,
}

fn default_conversation_type() -> String {
    Conversation::TYPE_CHAT.to_string()
}

impl Conversation {
    pub const TYPE_CHAT: &'static str = "chat";
    pub const TYPE_HEARTBEAT: &'static str = "heartbeat";
    pub const TYPE_INTERACTIVE: &'static str = "interactive";

    pub fn new(id: impl Into<String>, title: impl Into<String>, now_epoch_ms: i64) -> Self {
        Self {
            id: id.into(),
            messages: Vec::new(),
            created_at: now_epoch_ms,
            updated_at: now_epoch_ms,
            title: title.into(),
            r#type: Self::TYPE_CHAT.to_string(),
            shell_transcript: Vec::new(),
            pinned: false,
            folder_id: None,
            archived: false,
            pinned_notes: String::new(),
            project_id: None,
            worktree_id: None,
            work_task_id: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationFolder {
    pub id: String,
    pub name: String,
    pub color_hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub name: String,
    pub root_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub archived: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeStatus {
    #[default]
    Active,
    Missing,
    Removed,
    Merged,
}

impl WorktreeStatus {
    pub const ALL: &'static [WorktreeStatus] =
        &[Self::Active, Self::Missing, Self::Removed, Self::Merged];

    /// Stable persisted id (snake_case, same strings as serde).
    pub fn as_name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Missing => "missing",
            Self::Removed => "removed",
            Self::Merged => "merged",
        }
    }

    /// Inverse of [`WorktreeStatus::as_name`]; unknown/corrupt values fall
    /// back to [`WorktreeStatus::Active`].
    pub fn from_name(raw: &str) -> Self {
        match raw.trim().trim_matches('"') {
            "missing" => Self::Missing,
            "removed" => Self::Removed,
            "merged" => Self::Merged,
            _ => Self::Active,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Worktree {
    pub id: String,
    pub project_id: String,
    pub path: String,
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    #[serde(default)]
    pub status: WorktreeStatus,
    pub created_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorkTaskStatus {
    #[default]
    Queued,
    Running,
    AwaitingReview,
    ChangesRequested,
    Done,
    Failed,
    Cancelled,
}

impl WorkTaskStatus {
    pub const ALL: &'static [WorkTaskStatus] = &[
        Self::Queued,
        Self::Running,
        Self::AwaitingReview,
        Self::ChangesRequested,
        Self::Done,
        Self::Failed,
        Self::Cancelled,
    ];

    /// Stable persisted id (snake_case, same strings as serde).
    pub fn as_name(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::AwaitingReview => "awaiting_review",
            Self::ChangesRequested => "changes_requested",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Inverse of [`WorkTaskStatus::as_name`]; unknown/corrupt values fall
    /// back to [`WorkTaskStatus::Queued`].
    pub fn from_name(raw: &str) -> Self {
        match raw.trim().trim_matches('"') {
            "running" => Self::Running,
            "awaiting_review" => Self::AwaitingReview,
            "changes_requested" => Self::ChangesRequested,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Queued,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkTask {
    pub id: String,
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    pub title: String,
    pub prompt: String,
    #[serde(default)]
    pub status: WorkTaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// Safety preset id string (`"safe"` / `"standard"` / `"full_access"`,
    /// see [`SafetyPreset::id`]); `None` = inherit the default preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_depth: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Docs call this concept a "Dispatch"; the type name stays `WorkTask` to
/// avoid colliding with `ScheduledTask`.
pub type Dispatch = WorkTask;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewAnnotation {
    pub id: String,
    pub work_task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<String>,
    pub body: String,
    #[serde(default)]
    pub resolved: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LocalEngineLaunchConfig {
    pub selected_local_model_id: String,
    pub gpu_layers: i32,
    pub vram_headroom_mb: i32,
    pub threads: i32,
    pub ctx_size: i32,
    #[serde(alias = "flashAttentionEnabled")]
    pub flash_attn: bool,
    #[serde(alias = "kvCacheQuantType")]
    pub kv_cache_quant: String,
    #[serde(default)]
    pub kv_cache_in_ram: bool,
    /// MoE expert CPU offload for GGUF models: 0 = Auto, -1 = All experts in RAM (-cmoe),
    /// N > 0 = First N MoE layers in RAM (-ncmoe N) while keeping attention/KV/hot experts on GPU.
    #[serde(default)]
    pub moe_cpu_layers: i32,
    #[serde(default = "default_ram_cache_mb")]
    pub ram_cache_mb: i32,
    #[serde(alias = "cacheReuseTokens")]
    pub cache_reuse: i32,
    pub mmproj_path: String,
    #[serde(alias = "externalServerUrl")]
    pub external_url: String,
    #[serde(default, alias = "externalServerApiKey")]
    pub external_api_key: String,
    #[serde(alias = "serverExecutablePath")]
    pub server_exe_path: String,
    /// When true, binds the managed local `llama-server` to `0.0.0.0` (requiring `lan_api_key`
    /// bearer auth) so thin office client PCs can share this workstation's local model over LAN.
    #[serde(default)]
    pub share_on_lan: bool,
    #[serde(default)]
    pub lan_api_key: String,
    pub idle_unload_minutes: i32,
    /// Folders searched in place for `.gguf` models, in addition to the app's own models folder.
    pub model_folders: Vec<String>,
}

impl LocalEngineLaunchConfig {
    pub const DEFAULT_GPU_LAYERS: i32 = 99;
    pub const MAX_GPU_LAYERS: i32 = 999;
    pub const DEFAULT_VRAM_HEADROOM_MB: i32 = 1_536;
    pub const MAX_VRAM_HEADROOM_MB: i32 = 16_384;
    pub const MAX_THREADS: i32 = 256;
    pub const MAX_CTX_SIZE: i32 = 262_144;
    pub const KV_QUANT_F16: &'static str = "f16";
    pub const KV_QUANT_Q8_0: &'static str = "q8_0";
    pub const KV_QUANT_Q4_0: &'static str = "q4_0";
    pub const DEFAULT_KV_CACHE_QUANT: &'static str = Self::KV_QUANT_Q8_0;
    pub const DEFAULT_CACHE_REUSE: i32 = 256;
    pub const MAX_CACHE_REUSE: i32 = 8_192;
    pub const DEFAULT_RAM_CACHE_MB: i32 = 8_192;
    pub const MAX_RAM_CACHE_MB: i32 = 65_536;
    pub const DEFAULT_IDLE_UNLOAD_MINUTES: i32 = 15;
    pub const MAX_IDLE_UNLOAD_MINUTES: i32 = 1_440;

    pub fn normalize_kv_cache_quant(raw: &str) -> String {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "off" | "none" | "f16" => Self::KV_QUANT_F16.to_string(),
            "q4_0" => Self::KV_QUANT_Q4_0.to_string(),
            _ => Self::KV_QUANT_Q8_0.to_string(),
        }
    }

    pub fn normalized(&self) -> Self {
        Self {
            selected_local_model_id: self.selected_local_model_id.trim().to_string(),
            gpu_layers: if self.gpu_layers < 0 {
                Self::DEFAULT_GPU_LAYERS
            } else {
                self.gpu_layers.min(Self::MAX_GPU_LAYERS)
            },
            vram_headroom_mb: self.vram_headroom_mb.clamp(0, Self::MAX_VRAM_HEADROOM_MB),
            threads: self.threads.clamp(0, Self::MAX_THREADS),
            ctx_size: self.ctx_size.clamp(0, Self::MAX_CTX_SIZE),
            flash_attn: self.flash_attn,
            kv_cache_quant: Self::normalize_kv_cache_quant(&self.kv_cache_quant),
            kv_cache_in_ram: self.kv_cache_in_ram,
            moe_cpu_layers: self.moe_cpu_layers.clamp(-1, 256),
            ram_cache_mb: self.ram_cache_mb.clamp(0, Self::MAX_RAM_CACHE_MB),
            cache_reuse: self.cache_reuse.clamp(0, Self::MAX_CACHE_REUSE),
            mmproj_path: self.mmproj_path.trim().to_string(),
            external_url: self.external_url.trim().to_string(),
            external_api_key: self.external_api_key.trim().to_string(),
            server_exe_path: self.server_exe_path.trim().to_string(),
            share_on_lan: self.share_on_lan,
            lan_api_key: self.lan_api_key.trim().to_string(),
            idle_unload_minutes: self
                .idle_unload_minutes
                .clamp(0, Self::MAX_IDLE_UNLOAD_MINUTES),
            model_folders: {
                let mut seen = std::collections::HashSet::new();
                self.model_folders
                    .iter()
                    .map(|p| {
                        p.trim()
                            .replace('/', "\\")
                            .trim_end_matches('\\')
                            .to_string()
                    })
                    .map(|p| {
                        if p.ends_with(':') {
                            format!("{p}\\")
                        } else {
                            p
                        }
                    })
                    .filter(|p| !p.is_empty() && seen.insert(p.to_ascii_lowercase()))
                    .collect()
            },
        }
    }
}

fn default_ram_cache_mb() -> i32 {
    LocalEngineLaunchConfig::DEFAULT_RAM_CACHE_MB
}

impl Default for LocalEngineLaunchConfig {
    fn default() -> Self {
        Self {
            selected_local_model_id: String::new(),
            gpu_layers: Self::DEFAULT_GPU_LAYERS,
            vram_headroom_mb: Self::DEFAULT_VRAM_HEADROOM_MB,
            threads: 0,
            ctx_size: 0,
            flash_attn: true,
            kv_cache_quant: Self::DEFAULT_KV_CACHE_QUANT.to_string(),
            kv_cache_in_ram: false,
            moe_cpu_layers: 0,
            ram_cache_mb: Self::DEFAULT_RAM_CACHE_MB,
            cache_reuse: Self::DEFAULT_CACHE_REUSE,
            mmproj_path: String::new(),
            external_url: String::new(),
            external_api_key: String::new(),
            server_exe_path: String::new(),
            share_on_lan: false,
            lan_api_key: String::new(),
            idle_unload_minutes: Self::DEFAULT_IDLE_UNLOAD_MINUTES,
            model_folders: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceInstance {
    pub instance_id: String,
    pub service_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedFolderConfig {
    pub path: String,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
    OledBlack,
    FrostIron,
    EmberAsh,
    SeidrViolet,
    TideSalt,
    BloodBronze,
    BirchSage,
    LinenCobalt,
    LanternSlate,
    LinuxTerminal,
    LinuxUbuntu,
    AppleLight,
    AppleDark,
    Custom,
}

impl ThemeMode {
    pub const ALL: &'static [ThemeMode] = &[
        Self::System,
        Self::Light,
        Self::Dark,
        Self::OledBlack,
        Self::FrostIron,
        Self::EmberAsh,
        Self::SeidrViolet,
        Self::TideSalt,
        Self::BloodBronze,
        Self::BirchSage,
        Self::LinenCobalt,
        Self::LanternSlate,
        Self::LinuxTerminal,
        Self::LinuxUbuntu,
        Self::AppleLight,
        Self::AppleDark,
        Self::Custom,
    ];

    pub fn from_name(raw: &str) -> Self {
        match raw.trim() {
            "System" => Self::System,
            "Light" => Self::Light,
            "Dark" => Self::Dark,
            "OledBlack" => Self::OledBlack,
            "FrostIron" => Self::FrostIron,
            "EmberAsh" => Self::EmberAsh,
            "SeidrViolet" => Self::SeidrViolet,
            "TideSalt" => Self::TideSalt,
            "BloodBronze" => Self::BloodBronze,
            "BirchSage" => Self::BirchSage,
            "LinenCobalt" => Self::LinenCobalt,
            "LanternSlate" => Self::LanternSlate,
            "LinuxTerminal" => Self::LinuxTerminal,
            "LinuxUbuntu" => Self::LinuxUbuntu,
            "AppleLight" => Self::AppleLight,
            "AppleDark" => Self::AppleDark,
            "Custom" => Self::Custom,
            _ => Self::Dark,
        }
    }

    pub fn as_name(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::OledBlack => "OledBlack",
            Self::FrostIron => "FrostIron",
            Self::EmberAsh => "EmberAsh",
            Self::SeidrViolet => "SeidrViolet",
            Self::TideSalt => "TideSalt",
            Self::BloodBronze => "BloodBronze",
            Self::BirchSage => "BirchSage",
            Self::LinenCobalt => "LinenCobalt",
            Self::LanternSlate => "LanternSlate",
            Self::LinuxTerminal => "LinuxTerminal",
            Self::LinuxUbuntu => "LinuxUbuntu",
            Self::AppleLight => "AppleLight",
            Self::AppleDark => "AppleDark",
            Self::Custom => "Custom",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Parchment & Gold",
            Self::Dark => "Obsidian & Gold",
            Self::OledBlack => "OLED Black",
            Self::FrostIron => "Frost & Iron",
            Self::EmberAsh => "Ember & Ash",
            Self::SeidrViolet => "Seidr",
            Self::TideSalt => "Tide & Salt",
            Self::BloodBronze => "Blood & Bronze",
            Self::BirchSage => "Birch & Sage",
            Self::LinenCobalt => "Linen & Cobalt",
            Self::LanternSlate => "Lantern & Slate",
            Self::LinuxTerminal => "Linux Terminal",
            Self::LinuxUbuntu => "Ubuntu Yaru",
            Self::AppleLight => "Apple Light",
            Self::AppleDark => "Apple Dark",
            Self::Custom => "Custom",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CanvasBackground {
    #[default]
    ThemeDefault,
    OledBlack,
    DeepObsidian,
    MidnightSlate,
    ForestMist,
    WarmParchment,
    CustomColor,
}

impl CanvasBackground {
    pub const ALL: &'static [CanvasBackground] = &[
        Self::ThemeDefault,
        Self::OledBlack,
        Self::DeepObsidian,
        Self::MidnightSlate,
        Self::ForestMist,
        Self::WarmParchment,
        Self::CustomColor,
    ];

    pub fn from_name(raw: &str) -> Self {
        match raw.trim() {
            "ThemeDefault" => Self::ThemeDefault,
            "OledBlack" => Self::OledBlack,
            "DeepObsidian" => Self::DeepObsidian,
            "MidnightSlate" => Self::MidnightSlate,
            "ForestMist" => Self::ForestMist,
            "WarmParchment" => Self::WarmParchment,
            "CustomColor" => Self::CustomColor,
            _ => Self::ThemeDefault,
        }
    }

    pub fn as_name(self) -> &'static str {
        match self {
            Self::ThemeDefault => "ThemeDefault",
            Self::OledBlack => "OledBlack",
            Self::DeepObsidian => "DeepObsidian",
            Self::MidnightSlate => "MidnightSlate",
            Self::ForestMist => "ForestMist",
            Self::WarmParchment => "WarmParchment",
            Self::CustomColor => "CustomColor",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::ThemeDefault => "Theme Default",
            Self::OledBlack => "OLED Black",
            Self::DeepObsidian => "Deep Obsidian",
            Self::MidnightSlate => "Midnight Slate",
            Self::ForestMist => "Forest Mist",
            Self::WarmParchment => "Warm Parchment",
            Self::CustomColor => "Custom Color",
        }
    }

    pub fn preview_argb(self) -> u32 {
        match self {
            Self::ThemeDefault => 0xFF14_1210,
            Self::OledBlack => 0xFF00_0000,
            Self::DeepObsidian => 0xFF0B_0A08,
            Self::MidnightSlate => 0xFF0B_1017,
            Self::ForestMist => 0xFF0A_1410,
            Self::WarmParchment => 0xFFF2_ECE1,
            Self::CustomColor => 0xFF16_1821,
        }
    }

    pub fn is_dark_canvas(self) -> Option<bool> {
        match self {
            Self::ThemeDefault | Self::CustomColor => None,
            Self::WarmParchment => Some(false),
            _ => Some(true),
        }
    }
}

/// User-facing safety preset (the "language layer" data contract).
///
/// Persisted in settings under `safety_preset` via `AppSettings::safety_preset`
/// / `set_safety_preset` (see settings.rs); the stored value is the plain
/// snake_case [`SafetyPreset::id`], like `ThemeMode::as_name`.
///
/// Predicate semantics (S1 — coordinator/red-team refine in S2): each
/// `allows_*` predicate answers "may this proceed *without asking again*",
/// not "is this capability ceiling reached at all". Read them conjunctively
/// for unattended work, e.g. unattended shell requires
/// `allows_unattended() && allows_shell()`:
///
/// | preset     | file edits | shell | network | unattended |
/// |------------|------------|-------|---------|------------|
/// | Safe       | false      | false | false   | false      |
/// | Standard   | true       | false | false   | true       |
/// | FullAccess | true       | true  | true    | true       |
///
/// Standard can still run commands / use the network interactively after
/// asking (see [`SafetyPreset::layman_summary`]); its shell/network predicates
/// are false only because it may not do so silently. Standard `allow_unattended`
/// covers only no-ask file edits inside the user-picked root (scope enforced
/// by callers, not here).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SafetyPreset {
    /// S51: default for new installs (Read-Only first-run posture).
    #[default]
    Safe,
    Standard,
    FullAccess,
}

impl SafetyPreset {
    pub const ALL: &'static [SafetyPreset] = &[Self::Safe, Self::Standard, Self::FullAccess];

    /// Stable persisted id: `"safe"` / `"standard"` / `"full_access"`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Safe => "safe",
            Self::Standard => "standard",
            Self::FullAccess => "full_access",
        }
    }

    /// Inverse of [`SafetyPreset::id`]; unknown/corrupt values fall back to
    /// [`SafetyPreset::Safe`] (also tolerates a JSON-quoted string).
    pub fn from_name(raw: &str) -> Self {
        match raw.trim().trim_matches('"') {
            "safe" => Self::Safe,
            "standard" => Self::Standard,
            "full_access" => Self::FullAccess,
            _ => Self::Safe,
        }
    }

    /// User-approved plain-language summary shown in the UI. Exact wording —
    /// do not paraphrase without product approval.
    pub fn layman_summary(self) -> &'static str {
        match self {
            Self::Safe => "Look and suggest only — never changes your files.",
            Self::Standard => {
                "Edits only in the folder you picked, and asks before running commands, using the internet, or spending more."
            }
            Self::FullAccess => "Can do anything — only pick this if you understand the risks.",
        }
    }

    /// May files be edited without asking again?
    /// Safe: never. Standard: yes, but only within the user-picked root
    /// (root scoping is the caller's job). FullAccess: yes, anywhere.
    pub fn allows_file_edits(self) -> bool {
        match self {
            Self::Safe => false,
            Self::Standard | Self::FullAccess => true,
        }
    }

    /// May shell commands run without asking again?
    /// Safe: never. Standard: only after asking interactively (so `false`
    /// here), never silently/unattended. FullAccess: yes.
    pub fn allows_shell(self) -> bool {
        match self {
            Self::Safe | Self::Standard => false,
            Self::FullAccess => true,
        }
    }

    /// May the network be used without asking again (incl. spending)?
    /// Safe: never. Standard: only after asking (so `false` here).
    /// FullAccess: yes.
    pub fn allows_network(self) -> bool {
        match self {
            Self::Safe | Self::Standard => false,
            Self::FullAccess => true,
        }
    }

    /// May work proceed unattended (no human present) for actions that are
    /// otherwise allowed without asking? Read conjunctively with the other
    /// predicates. Safe: never (must never write unattended — indeed never
    /// writes at all). Standard: yes, covering only no-ask file edits inside
    /// the picked root; unattended shell/network remain gated off by
    /// `allows_shell`/`allows_network` above. FullAccess: yes.
    pub fn allows_unattended(self) -> bool {
        match self {
            Self::Safe => false,
            Self::Standard | Self::FullAccess => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MemoryCategory {
    #[default]
    General,
    Learning,
    Error,
    Preference,
}

impl MemoryCategory {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Learning => "learning",
            Self::Error => "error",
            Self::Preference => "preference",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEntry {
    pub key: String,
    pub content: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub category: MemoryCategory,
    #[serde(default = "default_hit_count")]
    pub hit_count: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

fn default_hit_count() -> i32 {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TaskStatus {
    #[default]
    Pending,
    Completed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TaskTrigger {
    #[default]
    Time,
    Cron,
    Heartbeat,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskExecutionLogEntry {
    pub timestamp_epoch_ms: i64,
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Lifetime of a newly paired-device bearer token (S23 audit):
/// 90 days. Long enough that a phone used daily does not need
/// re-pairing every few weeks, short enough that a token leaked off
/// the (cleartext) LAN stops working within a quarter even if the
/// user never revokes the device. Home is here, next to
/// [`PairedDevice`], because the expiry is part of the persisted
/// device record's contract; `settings.rs` only stamps it at
/// construction time.
pub const TOKEN_LIFETIME_MS: i64 = 90 * 24 * 3600 * 1000;

/// A phone paired with this desktop for approve/view control (S8b).
/// Only the SHA-256 hash of the device token is stored — never the
/// token itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedDevice {
    pub id: String,
    pub name: String,
    pub token_hash: String,
    pub created_at_epoch_ms: i64,
    /// S16: "lan" (direct HTTP pairing) or "relay" (E2E via gestu.ca).
    #[serde(default = "default_pairing_transport")]
    pub transport: String,
    /// S23: token expiry (epoch ms). `None` = never expires. Old
    /// stored JSON without this field decodes to `None`, so tokens
    /// for devices paired before this field existed stay valid
    /// (intended backward compatibility); devices paired afterwards
    /// get `Some(created + TOKEN_LIFETIME_MS)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_epoch_ms: Option<i64>,
}

fn default_pairing_transport() -> String {
    "lan".to_string()
}

/// S16: active relay pairing state (secret lives in the DPAPI-backed
/// settings store like every other secret here).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayPairing {
    pub device_id: String,
    pub secret: String,
    pub phone_pubkey_b64: String,
    pub phone_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTask {
    pub id: String,
    pub description: String,
    pub prompt: String,
    pub scheduled_at_epoch_ms: i64,
    pub created_at_epoch_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    #[serde(default)]
    pub trigger: TaskTrigger,
    #[serde(default)]
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_result: Option<String>,
    #[serde(default)]
    pub consecutive_failures: i32,
    /// A manual retry is one attempt, even if the next failure is transient.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reviewed_retry: bool,
    #[serde(default)]
    pub running_since_epoch_ms: i64,
    #[serde(default)]
    pub recent_executions: Vec<TaskExecutionLogEntry>,
    #[serde(default)]
    pub is_hidden: bool,
    /// S7a: when set, the task is project-bound — its due run dispatches a
    /// scoped [`WorkTask`] in this project instead of the legacy unattended
    /// turn. `None` (incl. pre-S7a stored JSON) keeps the legacy path.
    #[serde(default)]
    pub project_id: Option<String>,
    /// S7a: safety preset id (`"safe"` / `"standard"` / `"full_access"`,
    /// see [`SafetyPreset::id`]) for the dispatched job; `None` = the
    /// scheduled-dispatch default (`Standard`, resolved in gestu-app —
    /// never the interactive settings preset silently).
    #[serde(default)]
    pub safety_preset: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CommitmentBasis {
    #[default]
    UserRequest,
    Promise,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CommitmentStatus {
    #[default]
    Open,
    Done,
    Cancelled,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Commitment {
    pub id: String,
    pub text: String,
    pub due_at_epoch_ms: i64,
    pub created_at_epoch_ms: i64,
    pub updated_at_epoch_ms: i64,
    #[serde(default)]
    pub basis: CommitmentBasis,
    #[serde(default)]
    pub quote: String,
    #[serde(default)]
    pub status: CommitmentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notified_at_epoch_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_delivery_attempt_at_epoch_ms: Option<i64>,
    #[serde(default)]
    pub notification_delivered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at_epoch_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_from_conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_from_conversation_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_task_id: Option<String>,
    #[serde(default)]
    pub in_schedule: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RunKind {
    Scheduled,
    Heartbeat,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RunStatus {
    Ok,
    Failed,
    Timeout,
    Cancelled,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRecord {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub task_description: String,
    pub kind: RunKind,
    pub started_at_epoch_ms: i64,
    pub ended_at_epoch_ms: i64,
    pub status: RunStatus,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub tool_call_count: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
    #[serde(default)]
    pub notification_delivered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatLogEntry {
    pub timestamp_epoch_ms: i64,
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_heartbeat_interval")]
    pub interval_minutes: i32,
    #[serde(default = "default_active_start")]
    pub active_hours_start: i32,
    #[serde(default = "default_active_end")]
    pub active_hours_end: i32,
    #[serde(default)]
    pub last_heartbeat_epoch_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heartbeat_instance_id: Option<String>,
    #[serde(default)]
    pub last_heartbeat_attempt_epoch_ms: i64,
    #[serde(default)]
    pub consecutive_failures: i32,
}

fn default_true() -> bool {
    true
}
fn default_heartbeat_interval() -> i32 {
    180
}
fn default_active_start() -> i32 {
    8
}
fn default_active_end() -> i32 {
    22
}

impl Default for HeartbeatConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_minutes: 180,
            active_hours_start: 8,
            active_hours_end: 22,
            last_heartbeat_epoch_ms: 0,
            heartbeat_instance_id: None,
            last_heartbeat_attempt_epoch_ms: 0,
            consecutive_failures: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum McpTransportType {
    #[default]
    Http,
    Stdio,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOAuthConfig {
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub authorization_server: Option<String>,
    #[serde(default)]
    pub token_endpoint: Option<String>,
    #[serde(default)]
    pub registration_endpoint: Option<String>,
    #[serde(default)]
    pub redirect_port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub is_enabled: bool,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub transport_type: McpTransportType,
    #[serde(default)]
    pub require_write_confirmation: bool,
    #[serde(default)]
    pub oauth: Option<McpOAuthConfig>,
}

impl McpServerConfig {
    pub fn resolved_transport(&self) -> McpTransportType {
        if self.transport_type == McpTransportType::Stdio
            || (self.url.trim().is_empty() && !self.command.trim().is_empty())
        {
            McpTransportType::Stdio
        } else {
            McpTransportType::Http
        }
    }

    pub fn is_stdio(&self) -> bool {
        self.resolved_transport() == McpTransportType::Stdio
    }

    pub fn display_target(&self) -> String {
        if self.is_stdio() {
            let mut parts = vec![self.command.clone()];
            parts.extend(self.args.iter().cloned());
            parts.join(" ").trim().to_string()
        } else {
            self.url.clone()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustLedgerEntry {
    pub id: String,
    pub timestamp_epoch_ms: i64,
    pub event_type: String,
    pub family: String,
    pub trigger: String,
    pub actor: String,
    pub authority: String,
    pub outcome: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safety_preset_default_is_safe() {
        assert_eq!(SafetyPreset::default(), SafetyPreset::Safe);
    }

    #[test]
    fn safety_preset_ids_and_serde_are_snake_case() {
        assert_eq!(SafetyPreset::Safe.id(), "safe");
        assert_eq!(SafetyPreset::Standard.id(), "standard");
        assert_eq!(SafetyPreset::FullAccess.id(), "full_access");
        assert_eq!(
            serde_json::to_string(&SafetyPreset::Safe).unwrap(),
            "\"safe\""
        );
        assert_eq!(
            serde_json::to_string(&SafetyPreset::Standard).unwrap(),
            "\"standard\""
        );
        assert_eq!(
            serde_json::to_string(&SafetyPreset::FullAccess).unwrap(),
            "\"full_access\""
        );
        for preset in SafetyPreset::ALL.iter().copied() {
            assert_eq!(SafetyPreset::from_name(preset.id()), preset);
            let json = serde_json::to_string(&preset).unwrap();
            assert_eq!(serde_json::from_str::<SafetyPreset>(&json).unwrap(), preset);
        }
    }

    #[test]
    fn safety_preset_from_name_falls_back_to_safe_on_corrupt() {
        assert_eq!(SafetyPreset::from_name(""), SafetyPreset::Safe);
        assert_eq!(SafetyPreset::from_name("garbage!!"), SafetyPreset::Safe);
        assert_eq!(SafetyPreset::from_name("FULL_ACCESS"), SafetyPreset::Safe);
    }

    #[test]
    fn safety_preset_layman_summaries_are_exact() {
        assert_eq!(
            SafetyPreset::Safe.layman_summary(),
            "Look and suggest only — never changes your files."
        );
        assert_eq!(
            SafetyPreset::Standard.layman_summary(),
            "Edits only in the folder you picked, and asks before running commands, using the internet, or spending more."
        );
        assert_eq!(
            SafetyPreset::FullAccess.layman_summary(),
            "Can do anything — only pick this if you understand the risks."
        );
    }

    #[test]
    fn safety_preset_predicates_sanity() {
        let safe = SafetyPreset::Safe;
        assert!(!safe.allows_file_edits());
        assert!(!safe.allows_shell());
        assert!(!safe.allows_network());
        assert!(!safe.allows_unattended());

        let standard = SafetyPreset::Standard;
        assert!(standard.allows_file_edits());
        assert!(!standard.allows_shell());
        assert!(!standard.allows_network());
        assert!(standard.allows_unattended());
        // Conjunctive unattended reading: Standard unattended may edit in
        // root, but unattended shell/network stay gated off.
        assert!(standard.allows_unattended() && standard.allows_file_edits());
        assert!(!(standard.allows_unattended() && standard.allows_shell()));
        assert!(!(standard.allows_unattended() && standard.allows_network()));

        let full = SafetyPreset::FullAccess;
        assert!(full.allows_file_edits());
        assert!(full.allows_shell());
        assert!(full.allows_network());
        assert!(full.allows_unattended());
    }

    #[test]
    fn paired_device_serde_with_and_without_expiry() {
        // Old stored JSON has no expiresAtEpochMs key -> None
        // (never expires; pre-S23 tokens stay valid) and the field
        // is omitted again on serialize.
        let old_json =
            r#"{"id":"d1","name":"Pixel","tokenHash":"h","createdAtEpochMs":5,"transport":"lan"}"#;
        let old: PairedDevice = serde_json::from_str(old_json).expect("old JSON parses");
        assert_eq!(old.expires_at_epoch_ms, None);
        let old_out = serde_json::to_string(&old).expect("serialize");
        assert!(
            !old_out.contains("expiresAtEpochMs"),
            "None expiry must be skipped, got {old_out}"
        );

        // New shape: expiry present round-trips exactly.
        let device = PairedDevice {
            id: "d2".into(),
            name: "Tablet".into(),
            token_hash: "h2".into(),
            created_at_epoch_ms: 5,
            transport: "relay".into(),
            expires_at_epoch_ms: Some(5 + TOKEN_LIFETIME_MS),
        };
        let json = serde_json::to_string(&device).expect("serialize");
        assert!(
            json.contains(r#""expiresAtEpochMs":7776000005"#),
            "got {json}"
        );
        let back: PairedDevice = serde_json::from_str(&json).expect("round-trip parses");
        assert_eq!(back, device);
        assert_eq!(TOKEN_LIFETIME_MS, 90 * 24 * 3600 * 1000);
    }

    #[test]
    fn scheduled_task_old_json_without_s7a_fields_parses_to_none() {
        // Pre-S7a stored shape: no projectId / safetyPreset keys at all.
        let old_json = r#"{"id":"t1","description":"Nightly","prompt":"tidy","scheduledAtEpochMs":1000,"createdAtEpochMs":500}"#;
        let task: ScheduledTask = serde_json::from_str(old_json).expect("old JSON parses");
        assert_eq!(task.project_id, None);
        assert_eq!(task.safety_preset, None);
        assert_eq!(task.id, "t1");
        assert_eq!(task.prompt, "tidy");
    }

    #[test]
    fn scheduled_task_round_trip_preserves_s7a_fields() {
        let task = ScheduledTask {
            id: "t2".into(),
            description: "Nightly".into(),
            prompt: "tidy".into(),
            scheduled_at_epoch_ms: 1000,
            created_at_epoch_ms: 500,
            cron: None,
            trigger: TaskTrigger::Time,
            status: TaskStatus::Pending,
            last_result: None,
            consecutive_failures: 0,
            reviewed_retry: false,
            running_since_epoch_ms: 0,
            recent_executions: Vec::new(),
            is_hidden: false,
            project_id: Some("p1".into()),
            safety_preset: Some("safe".into()),
        };
        let json = serde_json::to_string(&task).expect("serialize");
        assert!(json.contains(r#""projectId":"p1""#), "got {json}");
        assert!(json.contains(r#""safetyPreset":"safe""#), "got {json}");
        let back: ScheduledTask = serde_json::from_str(&json).expect("round-trip parses");
        assert_eq!(back, task);
    }
}
