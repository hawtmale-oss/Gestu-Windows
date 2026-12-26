use reqwest::Client;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::stream::{LlmError, ServiceCredentials};

pub const DEFAULT_OPENAI_COMPATIBLE_BASE_URL: &str = "http://localhost:11434/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ApiProtocol {
    Responses,
    ChatCompletions,
    AnthropicMessages,
    GeminiGenerateContent,
    OnDevice,
    /// A local CLI agent binary (Claude Code, Codex, …) run as a subprocess
    /// per turn; the instance's base_url setting holds the command template.
    CliAgent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ReasoningRequestMode {
    #[default]
    None,
    ReasoningContent,
}

/// Model-id prefixes whose provider remaps `reasoning_effort` (DeepSeek V4 family): medium folds
/// onto high and the deepest tier is `max`. Mirrors Android's `DEEPSEEK_EFFORT_REMAP_MODEL_PREFIXES`.
pub const DEEPSEEK_EFFORT_REMAP_MODEL_PREFIXES: &[&str] = &["deepseek-v4", "deepseek-flash"];

fn model_key(model_id: &str) -> String {
    model_id
        .rsplit('/')
        .next()
        .unwrap_or(model_id)
        .to_ascii_lowercase()
}

/// Whether the provider remaps the effort it is asked for (see [`DEEPSEEK_EFFORT_REMAP_MODEL_PREFIXES`]).
pub fn remaps_thinking_effort(model_id: &str) -> bool {
    let key = model_key(model_id);
    DEEPSEEK_EFFORT_REMAP_MODEL_PREFIXES
        .iter()
        .any(|p| key.starts_with(p))
}

/// The wire tokens a provider or model family accepts for each reasoning level, ported from
/// Android's `ReasoningEffortScale`. A `None` max means the family has no tier beyond high, so
/// Max omits the field rather than sending a token the provider may refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ReasoningEffortScale {
    /// low / medium / high; no deeper tier.
    #[default]
    Default,
    /// xAI Grok: low / medium / high / xhigh.
    XaiGrok,
    /// DeepSeek V4: low / high / max (medium folds onto high).
    DeepSeekV4,
    /// Z.AI GLM-5.3: low / high / max; always thinks and refuses medium.
    Glm53,
    /// Meta Muse Ember, Spark, Wonder and Gestu managed aliases:
    /// 6-tier `minimal` / `low` / `medium` / `high` / `xhigh` / `max` (always-on, never `none`).
    MetaMuseSpark13,
    /// Meta Muse Glimmer 1.5 (30B): `none`/`off` + `low` / `medium` / `high` / `xhigh`.
    MetaMuseGlimmer15,
}

impl ReasoningEffortScale {
    pub fn for_service_and_model(service_id: &str, model_id: &str) -> Self {
        if remaps_thinking_effort(model_id) {
            return Self::DeepSeekV4;
        }
        let key = model_key(model_id);
        if key.starts_with("muse-glimmer-1.5") {
            return Self::MetaMuseGlimmer15;
        }
        if key.starts_with("muse-ember")
            || key.starts_with("muse-spark")
            || key.starts_with("muse-wonder")
            || matches!(
                key.as_str(),
                crate::pro::MANAGED_MODEL_ALIAS
                    | crate::pro::LITE_MANAGED_MODEL_ALIAS
                    | crate::pro::ULTRA_MANAGED_MODEL_ALIAS
            )
        {
            return Self::MetaMuseSpark13;
        }
        if key.starts_with("glm-5.3") {
            return Self::Glm53;
        }
        if service_id == "xai" {
            return Self::XaiGrok;
        }
        Self::Default
    }

    pub fn minimal(&self) -> &'static str {
        match self {
            Self::MetaMuseSpark13 => "minimal",
            Self::Default
            | Self::XaiGrok
            | Self::DeepSeekV4
            | Self::Glm53
            | Self::MetaMuseGlimmer15 => "low",
        }
    }

    pub fn low(&self) -> &'static str {
        "low"
    }

    pub fn medium(&self) -> &'static str {
        match self {
            Self::DeepSeekV4 | Self::Glm53 => "high",
            Self::Default
            | Self::XaiGrok
            | Self::MetaMuseSpark13
            | Self::MetaMuseGlimmer15 => "medium",
        }
    }

    pub fn high(&self) -> &'static str {
        "high"
    }

    pub fn xhigh(&self) -> Option<&'static str> {
        match self {
            Self::XaiGrok | Self::MetaMuseSpark13 | Self::MetaMuseGlimmer15 => Some("xhigh"),
            Self::Default | Self::DeepSeekV4 | Self::Glm53 => None,
        }
    }

    pub fn max(&self) -> Option<&'static str> {
        match self {
            Self::Default => None,
            Self::XaiGrok | Self::MetaMuseGlimmer15 => Some("xhigh"),
            Self::DeepSeekV4 | Self::Glm53 | Self::MetaMuseSpark13 => Some("max"),
        }
    }

    /// Whether this model family supports explicitly disabling reasoning (`"none"` / `"off"`).
    /// Always `false` for always-on Meta Muse Ember/Spark/Wonder (which return HTTP 400 on `none`).
    pub fn supports_off(&self) -> bool {
        matches!(self, Self::MetaMuseGlimmer15)
    }

    /// Whether Medium is a tier of its own here, rather than folded onto High.
    pub fn has_distinct_medium(&self) -> bool {
        self.medium() != self.high()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelDefinition {
    pub id: &'static str,
    pub subtitle: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteModelInfo {
    pub id: String,
    pub subtitle: String,
}

#[derive(Debug, Clone)]
pub struct ServiceDef {
    pub id: &'static str,
    pub display_name: &'static str,
    pub settings_key_prefix: &'static str,
    pub requires_api_key: bool,
    pub supports_optional_api_key: bool,
    pub api_key_url: Option<&'static str>,
    pub protocol: ApiProtocol,
    pub chat_url: &'static str,
    pub responses_url: Option<&'static str>,
    pub models_url: Option<&'static str>,
    pub models_response_is_array: bool,
    pub filter_active_strictly: bool,
    pub filter_by_model_type: bool,
    pub sort_models_by_id: bool,
    pub default_model: Option<&'static str>,
    pub default_models: &'static [ModelDefinition],
    pub is_on_device: bool,
    pub supports_pdf: bool,
    pub supports_images: bool,
    pub supports_streaming: bool,
    pub reasoning_request_mode: ReasoningRequestMode,
    pub reasoning_summaries: bool,
    pub responses_store: bool,
    pub encrypted_reasoning_replay: bool,
    pub message_phase: bool,
    pub typed_assistant_replay: bool,
    pub responses_models: &'static [&'static str],
    pub reasoning_off_effort: bool,
    pub previous_response_id: bool,
    pub request_input_token_limit: Option<usize>,
    pub default_responses_effort: Option<&'static str>,
    pub base_url_editable: bool,
    pub responses_id_prefix: Option<&'static str>,
    pub accepts_reasoning_effort: bool,
    pub reasoning_effort_scale: ReasoningEffortScale,
}

impl ServiceDef {
    pub fn default_base_url(&self) -> String {
        match self.id {
            "litert" => String::new(),
            "openai-compatible" => DEFAULT_OPENAI_COMPATIBLE_BASE_URL.to_string(),
            "gemini" => "https://generativelanguage.googleapis.com/v1beta".to_string(),
            "anthropic" => "https://api.anthropic.com/v1".to_string(),
            "deepinfra" => "https://api.deepinfra.com/v1".to_string(),
            _ => self
                .chat_url
                .strip_suffix("/chat/completions")
                .unwrap_or(self.chat_url)
                .trim_end_matches('/')
                .to_string(),
        }
    }

    pub fn api_key_setting_key(&self) -> String {
        format!("service_{}_api_key", self.settings_key_prefix)
    }

    pub fn model_id_setting_key(&self) -> String {
        format!("service_{}_model_id", self.settings_key_prefix)
    }

    pub fn base_url_setting_key(&self) -> String {
        format!("service_{}_base_url", self.settings_key_prefix)
    }
}

macro_rules! service_row {
    (
        id: $id:literal,
        display_name: $display:literal,
        prefix: $prefix:literal
        $(, requires_api_key: $req_key:expr)?
        $(, supports_optional_api_key: $opt_key:expr)?
        $(, api_key_url: $key_url:expr)?
        $(, protocol: $proto:expr)?
        $(, chat_url: $chat_url:literal)?
        $(, responses_url: $resp_url:expr)?
        $(, models_url: $models_url:expr)?
        $(, models_response_is_array: $models_arr:expr)?
        $(, filter_active_strictly: $filter_active:expr)?
        $(, filter_by_model_type: $filter_type:expr)?
        $(, sort_models_by_id: $sort_id:expr)?
        $(, default_model: $def_model:expr)?
        $(, default_models: $def_models:expr)?
        $(, is_on_device: $on_dev:expr)?
        $(, supports_pdf: $pdf:expr)?
        $(, supports_images: $imgs:expr)?
        $(, supports_streaming: $stream:expr)?
        $(, reasoning_request_mode: $rmode:expr)?
        $(, reasoning_summaries: $rsumm:expr)?
        $(, responses_store: $rstore:expr)?
        $(, encrypted_reasoning_replay: $enc:expr)?
        $(, message_phase: $phase:expr)?
        $(, typed_assistant_replay: $typed:expr)?
        $(, responses_models: $rmodels:expr)?
        $(, reasoning_off_effort: $roff:expr)?
        $(, previous_response_id: $prev_id:expr)?
        $(, request_input_token_limit: $limit:expr)?
        $(, default_responses_effort: $def_effort:expr)?
        $(, base_url_editable: $editable:expr)?
        $(, responses_id_prefix: $rid_prefix:expr)?
        $(, accepts_reasoning_effort: $accepts_re:expr)?
        $(, reasoning_effort_scale: $re_scale:expr)?
    ) => {{
        #[allow(unused_mut)]
        let mut s = ServiceDef {
            id: $id,
            display_name: $display,
            settings_key_prefix: $prefix,
            requires_api_key: true,
            supports_optional_api_key: false,
            api_key_url: None,
            protocol: ApiProtocol::Responses,
            chat_url: "",
            responses_url: None,
            models_url: None,
            models_response_is_array: false,
            filter_active_strictly: false,
            filter_by_model_type: false,
            sort_models_by_id: false,
            default_model: None,
            default_models: &[],
            is_on_device: false,
            supports_pdf: false,
            supports_images: true,
            supports_streaming: true,
            reasoning_request_mode: ReasoningRequestMode::None,
            reasoning_summaries: false,
            responses_store: false,
            encrypted_reasoning_replay: false,
            message_phase: false,
            typed_assistant_replay: false,
            responses_models: &[],
            reasoning_off_effort: false,
            previous_response_id: false,
            request_input_token_limit: None,
            default_responses_effort: None,
            base_url_editable: true,
            responses_id_prefix: None,
            accepts_reasoning_effort: false,
            reasoning_effort_scale: ReasoningEffortScale::Default,
        };
        $(s.requires_api_key = $req_key;)?
        $(s.supports_optional_api_key = $opt_key;)?
        $(s.api_key_url = $key_url;)?
        $(s.protocol = $proto;)?
        $(s.chat_url = $chat_url;)?
        $(s.responses_url = $resp_url;)?
        $(s.models_url = $models_url;)?
        $(s.models_response_is_array = $models_arr;)?
        $(s.filter_active_strictly = $filter_active;)?
        $(s.filter_by_model_type = $filter_type;)?
        $(s.sort_models_by_id = $sort_id;)?
        $(s.default_model = $def_model;)?
        $(s.default_models = $def_models;)?
        $(s.is_on_device = $on_dev;)?
        $(s.supports_pdf = $pdf;)?
        $(s.supports_images = $imgs;)?
        $(s.supports_streaming = $stream;)?
        $(s.reasoning_request_mode = $rmode;)?
        $(s.reasoning_summaries = $rsumm;)?
        $(s.responses_store = $rstore;)?
        $(s.encrypted_reasoning_replay = $enc;)?
        $(s.message_phase = $phase;)?
        $(s.typed_assistant_replay = $typed;)?
        $(s.responses_models = $rmodels;)?
        $(s.reasoning_off_effort = $roff;)?
        $(s.previous_response_id = $prev_id;)?
        $(s.request_input_token_limit = $limit;)?
        $(s.default_responses_effort = $def_effort;)?
        $(s.base_url_editable = $editable;)?
        $(s.responses_id_prefix = $rid_prefix;)?
        $(s.accepts_reasoning_effort = $accepts_re;)?
        $(s.reasoning_effort_scale = $re_scale;)?
        s
    }};
}

static DEEPSEEK_DEFAULTS: &[ModelDefinition] = &[
    ModelDefinition {
        id: "deepseek-flash",
        subtitle: "DeepSeek-V4.1-Flash-1214 (Computer Use ready)",
    },
    ModelDefinition {
        id: "deepseek-chat",
        subtitle: "DeepSeek Chat",
    },
    ModelDefinition {
        id: "deepseek-reasoner",
        subtitle: "DeepSeek Reasoner",
    },
];

static LONGCAT_DEFAULTS: &[ModelDefinition] = &[ModelDefinition {
    id: "LongCat-2.5",
    subtitle: "LongCat",
}];

static TOGETHER_RESPONSES_MODELS: &[&str] = &[
    "zai-org/GLM-5.2",
    "zai-org/GLM-5.3",
    "zai-org/GLM-5.3-Flash",
    "deepseek-ai/DeepSeek-V4.1-Flash-1214",
    "deepseek-ai/DeepSeek-V4.1-Flash-1214-fast",
    "deepseek-ai/DeepSeek-V4.1-Flash-1017",
];

static ZAI_DEFAULTS: &[ModelDefinition] = &[
    ModelDefinition {
        id: "glm-5.3",
        subtitle: "GLM-5.3",
    },
    ModelDefinition {
        id: "glm-5.3-flash",
        subtitle: "GLM-5.3 Flash",
    },
    ModelDefinition {
        id: "glm-5.2",
        subtitle: "GLM-5.2",
    },
    ModelDefinition {
        id: "glm-5.1",
        subtitle: "GLM-5.1",
    },
    ModelDefinition {
        id: "glm-5",
        subtitle: "GLM-5",
    },
];

static ZAI_CODING_DEFAULTS: &[ModelDefinition] = &[
    ModelDefinition {
        id: "glm-5.3",
        subtitle: "GLM-5.3",
    },
    ModelDefinition {
        id: "glm-5.3-flash",
        subtitle: "GLM-5.3 Flash",
    },
];

static MINIMAX_DEFAULTS: &[ModelDefinition] = &[
    ModelDefinition {
        id: "MiniMax-M3.1-Flash",
        subtitle: "MiniMax M3.1 Flash",
    },
    ModelDefinition {
        id: "MiniMax-M3",
        subtitle: "MiniMax M3",
    },
];

static FIREWORKS_DEFAULTS: &[ModelDefinition] = &[
    ModelDefinition {
        id: "accounts/fireworks/models/deepseek-v4p1-flash-1214",
        subtitle: "DeepSeek-V4.1-Flash-1214 (Computer Use ready)",
    },
    ModelDefinition {
        id: "accounts/fireworks/models/muse-spark-open",
        subtitle: "Muse Spark Open",
    },
    ModelDefinition {
        id: "accounts/fireworks/models/kimi-k3p1-pro",
        subtitle: "Kimi K3.1 Pro",
    },
    ModelDefinition {
        id: "accounts/fireworks/models/glm-5p3",
        subtitle: "GLM-5.3",
    },
    ModelDefinition {
        id: "accounts/fireworks/models/minimax-m3",
        subtitle: "MiniMax M3",
    },
    ModelDefinition {
        id: "accounts/fireworks/models/glm-5p3-flash",
        subtitle: "GLM-5.3 Flash",
    },
];

static OPENROUTER_DEFAULTS: &[ModelDefinition] = &[
    ModelDefinition {
        id: "google/gemma-4-31b-it:free",
        subtitle: "Google Gemma 4 31B (Free)",
    },
    ModelDefinition {
        id: "deepseek/deepseek-v4.1-flash-1214",
        subtitle: "DeepSeek-V4.1-Flash-1214 (Computer Use ready)",
    },
    ModelDefinition {
        id: "meta/muse-ember-1.1",
        subtitle: "Meta Muse Ember 1.1",
    },
    ModelDefinition {
        id: "meta/muse-spark-open",
        subtitle: "Meta Muse Spark Open",
    },
    ModelDefinition {
        id: "meta/muse-glimmer-1.5",
        subtitle: "Meta Muse Glimmer 1.5",
    },
];

static PERPLEXITY_DEFAULTS: &[ModelDefinition] = &[
    ModelDefinition {
        id: "openai/gpt-6.1-sol",
        subtitle: "OpenAI",
    },
    ModelDefinition {
        id: "openai/gpt-6-astra",
        subtitle: "OpenAI",
    },
    ModelDefinition {
        id: "openai/gpt-6-sol",
        subtitle: "OpenAI",
    },
    ModelDefinition {
        id: "openai/gpt-6-luna",
        subtitle: "OpenAI",
    },
    ModelDefinition {
        id: "openai/gpt-5.6-sol",
        subtitle: "OpenAI",
    },
    ModelDefinition {
        id: "openai/gpt-5.6-terra",
        subtitle: "OpenAI",
    },
    ModelDefinition {
        id: "openai/gpt-5.6-luna",
        subtitle: "OpenAI",
    },
    ModelDefinition {
        id: "openai/gpt-5.5",
        subtitle: "OpenAI",
    },
    ModelDefinition {
        id: "anthropic/claude-fable-5-2",
        subtitle: "Anthropic",
    },
    ModelDefinition {
        id: "anthropic/claude-opus-5-5",
        subtitle: "Anthropic",
    },
    ModelDefinition {
        id: "anthropic/claude-sonnet-5-5",
        subtitle: "Anthropic",
    },
    ModelDefinition {
        id: "anthropic/claude-haiku-5-5",
        subtitle: "Anthropic",
    },
    ModelDefinition {
        id: "google/gemini-4-argon",
        subtitle: "Google",
    },
    ModelDefinition {
        id: "google/gemini-4-carbon",
        subtitle: "Google",
    },
    ModelDefinition {
        id: "google/gemini-4-hydrogen",
        subtitle: "Google",
    },
    ModelDefinition {
        id: "xai/grok-4.7",
        subtitle: "xAI",
    },
    ModelDefinition {
        id: "xai/grok-4.6",
        subtitle: "xAI",
    },
    ModelDefinition {
        id: "xai/grok-4.5",
        subtitle: "xAI",
    },
    ModelDefinition {
        id: "perplexity/sonar",
        subtitle: "Perplexity",
    },
    ModelDefinition {
        id: "perplexity/kimi-k3",
        subtitle: "Perplexity",
    },
    ModelDefinition {
        id: "perplexity/glm-5.3",
        subtitle: "Perplexity",
    },
    ModelDefinition {
        id: "perplexity/glm-5.3-flash",
        subtitle: "Perplexity",
    },
    ModelDefinition {
        id: "perplexity/deepseek-v4-pro-0813",
        subtitle: "Perplexity",
    },
    ModelDefinition {
        id: "perplexity/nemotron-3.5-super-120b-a12b",
        subtitle: "Perplexity",
    },
];

static SAMBANOVA_RESPONSES_MODELS: &[&str] = &["gpt-oss-120b", "MiniMax-M3", "gemma-4-31B-it"];

static META_DEFAULTS: &[ModelDefinition] = &[
    ModelDefinition {
        id: "muse-ember-1.1",
        subtitle: "Muse Ember 1.1",
    },
    ModelDefinition {
        id: "muse-ember-1.0",
        subtitle: "Muse Ember 1.0",
    },
    ModelDefinition {
        id: "muse-spark-1.3",
        subtitle: "Muse Spark 1.3",
    },
    ModelDefinition {
        id: "muse-spark-1.2",
        subtitle: "Muse Spark 1.2",
    },
    ModelDefinition {
        id: "muse-spark-1.1",
        subtitle: "Muse Spark 1.1",
    },
    ModelDefinition {
        id: "muse-wonder-1.0",
        subtitle: "Muse Wonder 1.0",
    },
    ModelDefinition {
        id: "muse-spark-open",
        subtitle: "Muse Spark Open",
    },
    ModelDefinition {
        id: "muse-glimmer-1.5",
        subtitle: "Muse Glimmer 1.5",
    },
];

/// Returns all 32 supported providers in exact `Service.all` catalog order.
pub fn all_services() -> Vec<ServiceDef> {
    vec![
        // 1. AtlasCloud
        service_row!(
            id: "atlascloud",
            display_name: "Atlas Cloud",
            prefix: "atlascloud",
            api_key_url: Some("https://www.atlascloud.ai/console/api-keys"),
            chat_url: "https://api.atlascloud.ai/v1/chat/completions",
            responses_url: Some("https://api.atlascloud.ai/v1/responses"),
            models_url: Some("https://api.atlascloud.ai/v1/models"),
            accepts_reasoning_effort: true
        ),
        // 2. Gemini
        service_row!(
            id: "gemini",
            display_name: "Gemini",
            prefix: "gemini",
            api_key_url: Some("https://aistudio.google.com/apikey"),
            protocol: ApiProtocol::GeminiGenerateContent,
            chat_url: "https://generativelanguage.googleapis.com/v1beta/models/",
            default_model: Some("gemini-4-hydrogen"),
            supports_pdf: true
        ),
        // 3. Anthropic
        service_row!(
            id: "anthropic",
            display_name: "Anthropic",
            prefix: "anthropic",
            api_key_url: Some("https://console.anthropic.com/settings/keys"),
            protocol: ApiProtocol::AnthropicMessages,
            chat_url: "https://api.anthropic.com/v1/messages",
            models_url: Some("https://api.anthropic.com/v1/models"),
            default_model: Some("claude-opus-5-5"),
            supports_pdf: true
        ),
        // 4. OpenAI
        service_row!(
            id: "openai",
            display_name: "OpenAI",
            prefix: "openai",
            api_key_url: Some("https://platform.openai.com/api-keys"),
            chat_url: "https://api.openai.com/v1/chat/completions",
            responses_url: Some("https://api.openai.com/v1/responses"),
            models_url: Some("https://api.openai.com/v1/models"),
            default_model: Some("gpt-6-astra"),
            supports_pdf: true,
            reasoning_summaries: true,
            responses_store: true,
            encrypted_reasoning_replay: true,
            message_phase: true,
            accepts_reasoning_effort: true
        ),
        // 5. DeepSeek
        service_row!(
            id: "deepseek",
            display_name: "DeepSeek",
            prefix: "deepseek",
            api_key_url: Some("https://platform.deepseek.com/api_keys"),
            chat_url: "https://api.deepseek.com/chat/completions",
            responses_url: Some("https://api.deepseek.com/responses"),
            models_url: Some("https://api.deepseek.com/models"),
            default_model: Some("deepseek-flash"),
            default_models: DEEPSEEK_DEFAULTS,
            reasoning_request_mode: ReasoningRequestMode::ReasoningContent,
            reasoning_summaries: false,
            reasoning_off_effort: true,
            accepts_reasoning_effort: true,
            reasoning_effort_scale: ReasoningEffortScale::DeepSeekV4
        ),
        // 6. Mistral
        service_row!(
            id: "mistral",
            display_name: "Mistral",
            prefix: "mistral",
            api_key_url: Some("https://console.mistral.ai/api-keys"),
            chat_url: "https://api.mistral.ai/v1/chat/completions",
            responses_url: Some("https://api.mistral.ai/v1/responses"),
            models_url: Some("https://api.mistral.ai/v1/models"),
            default_model: Some("mistral-large-4"),
            supports_pdf: true,
            responses_store: true,
            accepts_reasoning_effort: true
        ),
        // 7. xAI
        service_row!(
            id: "xai",
            display_name: "xAI",
            prefix: "xai",
            api_key_url: Some("https://console.x.ai"),
            chat_url: "https://api.x.ai/v1/chat/completions",
            responses_url: Some("https://api.x.ai/v1/responses"),
            models_url: Some("https://api.x.ai/v1/models"),
            default_model: Some("grok-4.7"),
            reasoning_summaries: true,
            responses_store: true,
            encrypted_reasoning_replay: true,
            accepts_reasoning_effort: true,
            reasoning_effort_scale: ReasoningEffortScale::XaiGrok
        ),
        // 8. OpenRouter
        service_row!(
            id: "openrouter",
            display_name: "OpenRouter",
            prefix: "openrouter",
            api_key_url: Some("https://openrouter.ai/settings/keys"),
            protocol: ApiProtocol::ChatCompletions,
            chat_url: "https://openrouter.ai/api/v1/chat/completions",
            models_url: Some("https://openrouter.ai/api/v1/models"),
            default_model: Some("google/gemma-4-31b-it:free"),
            default_models: OPENROUTER_DEFAULTS,
            reasoning_request_mode: ReasoningRequestMode::ReasoningContent
        ),
        // 9. GroqCloud
        service_row!(
            id: "groqcloud",
            display_name: "GroqCloud",
            prefix: "groq",
            api_key_url: Some("https://console.groq.com/keys"),
            protocol: ApiProtocol::ChatCompletions,
            chat_url: "https://api.groq.com/openai/v1/chat/completions",
            models_url: Some("https://api.groq.com/openai/v1/models"),
            filter_active_strictly: true
        ),
        // 10. NVIDIA
        service_row!(
            id: "nvidia",
            display_name: "NVIDIA",
            prefix: "nvidia",
            api_key_url: Some("https://build.nvidia.com/settings/api-keys"),
            protocol: ApiProtocol::ChatCompletions,
            chat_url: "https://integrate.api.nvidia.com/v1/chat/completions",
            models_url: Some("https://integrate.api.nvidia.com/v1/models"),
            sort_models_by_id: true
        ),
        // 11. Cerebras
        service_row!(
            id: "cerebras",
            display_name: "Cerebras",
            prefix: "cerebras",
            api_key_url: Some("https://cloud.cerebras.ai/"),
            protocol: ApiProtocol::ChatCompletions,
            chat_url: "https://api.cerebras.ai/v1/chat/completions",
            models_url: Some("https://api.cerebras.ai/v1/models"),
            default_model: Some("qwen-3.8-27b"),
            accepts_reasoning_effort: true
        ),
        // 12. Ollama Cloud
        service_row!(
            id: "ollamacloud",
            display_name: "Ollama Cloud",
            prefix: "ollamacloud",
            api_key_url: Some("https://ollama.com/settings/keys"),
            chat_url: "https://ollama.com/v1/chat/completions",
            responses_url: Some("https://ollama.com/v1/responses"),
            models_url: Some("https://ollama.com/v1/models"),
            default_model: Some("gemma4:31b"),
            accepts_reasoning_effort: true
        ),
        // 13. LongCat
        service_row!(
            id: "longcat",
            display_name: "LongCat",
            prefix: "longcat",
            api_key_url: Some("https://longcat.chat/platform"),
            chat_url: "https://api.longcat.chat/openai/v1/chat/completions",
            responses_url: Some("https://api.longcat.chat/openai/v1/responses"),
            models_url: Some("https://api.longcat.chat/openai/v1/models"),
            default_model: Some("LongCat-2.5"),
            default_models: LONGCAT_DEFAULTS,
            reasoning_request_mode: ReasoningRequestMode::ReasoningContent,
            reasoning_summaries: true,
            accepts_reasoning_effort: true
        ),
        // 14. Together AI
        service_row!(
            id: "together",
            display_name: "Together AI",
            prefix: "together",
            api_key_url: Some("https://api.together.ai/settings/api-keys"),
            chat_url: "https://api.together.xyz/v1/chat/completions",
            responses_url: Some("https://api.together.xyz/v1/responses"),
            models_url: Some("https://api.together.xyz/v1/models"),
            models_response_is_array: true,
            filter_by_model_type: true,
            default_model: Some("zai-org/GLM-5.3"),
            encrypted_reasoning_replay: true,
            responses_models: TOGETHER_RESPONSES_MODELS,
            accepts_reasoning_effort: true
        ),
        // 15. Hugging Face
        service_row!(
            id: "huggingface",
            display_name: "Hugging Face",
            prefix: "huggingface",
            api_key_url: Some("https://huggingface.co/settings/tokens"),
            chat_url: "https://router.huggingface.co/v1/chat/completions",
            responses_url: Some("https://router.huggingface.co/v1/responses"),
            models_url: Some("https://router.huggingface.co/v1/models"),
            default_model: Some("openai/gpt-oss-120b:groq"),
            accepts_reasoning_effort: true
        ),
        // 16. Venice AI
        service_row!(
            id: "venice",
            display_name: "Venice AI",
            prefix: "venice",
            api_key_url: Some("https://venice.ai/settings/api?ref=DsZFKZ"),
            chat_url: "https://api.venice.ai/api/v1/chat/completions",
            responses_url: Some("https://api.venice.ai/api/v1/responses"),
            models_url: Some("https://api.venice.ai/api/v1/models"),
            reasoning_request_mode: ReasoningRequestMode::ReasoningContent,
            reasoning_summaries: true,
            encrypted_reasoning_replay: true,
            accepts_reasoning_effort: true
        ),
        // 17. Moonshot AI
        service_row!(
            id: "moonshot",
            display_name: "Moonshot AI",
            prefix: "moonshot",
            api_key_url: Some("https://platform.moonshot.cn/console/api-keys"),
            chat_url: "https://api.moonshot.cn/v1/chat/completions",
            responses_url: Some("https://api.moonshot.cn/v1/responses"),
            models_url: Some("https://api.moonshot.cn/v1/models"),
            default_model: Some("kimi-k3.1-pro"),
            reasoning_request_mode: ReasoningRequestMode::ReasoningContent
        ),
        // 18. Z.AI
        service_row!(
            id: "zai",
            display_name: "Z.AI",
            prefix: "zai",
            api_key_url: Some("https://z.ai/manage-apikey/apikey-list"),
            protocol: ApiProtocol::ChatCompletions,
            chat_url: "https://api.z.ai/api/paas/v4/chat/completions",
            models_url: Some("https://api.z.ai/api/paas/v4/models"),
            default_model: Some("glm-5.3"),
            default_models: ZAI_DEFAULTS,
            reasoning_request_mode: ReasoningRequestMode::ReasoningContent,
            accepts_reasoning_effort: true,
            reasoning_effort_scale: ReasoningEffortScale::Glm53
        ),
        // 19. Z.AI Coding Plan
        service_row!(
            id: "zai-coding-plan",
            display_name: "Z.AI Coding Plan",
            prefix: "zai-coding-plan",
            api_key_url: Some("https://z.ai/manage-apikey/apikey-list"),
            protocol: ApiProtocol::ChatCompletions,
            chat_url: "https://api.z.ai/api/coding/paas/v4/chat/completions",
            models_url: Some("https://api.z.ai/api/coding/paas/v4/models"),
            default_model: Some("glm-5.3"),
            default_models: ZAI_CODING_DEFAULTS,
            reasoning_request_mode: ReasoningRequestMode::ReasoningContent,
            accepts_reasoning_effort: true,
            reasoning_effort_scale: ReasoningEffortScale::Glm53
        ),
        // 20. MiniMax
        service_row!(
            id: "minimax",
            display_name: "MiniMax",
            prefix: "minimax",
            api_key_url: Some("https://platform.minimax.io"),
            chat_url: "https://api.minimax.io/v1/chat/completions",
            responses_url: Some("https://api.minimax.io/v1/responses"),
            models_url: Some("https://api.minimax.io/v1/models"),
            default_model: Some("MiniMax-M3.1-Flash"),
            default_models: MINIMAX_DEFAULTS,
            reasoning_request_mode: ReasoningRequestMode::ReasoningContent,
            accepts_reasoning_effort: true
        ),
        // 21. AIHubMix
        service_row!(
            id: "aihubmix",
            display_name: "AIHubMix",
            prefix: "aihubmix",
            api_key_url: Some("https://aihubmix.com/token"),
            chat_url: "https://aihubmix.com/v1/chat/completions",
            responses_url: Some("https://aihubmix.com/v1/responses"),
            models_url: Some("https://aihubmix.com/v1/models"),
            accepts_reasoning_effort: true
        ),
        // 22. Deep Infra
        service_row!(
            id: "deepinfra",
            display_name: "Deep Infra",
            prefix: "deepinfra",
            api_key_url: Some("https://deepinfra.com/dash/api_keys"),
            chat_url: "https://api.deepinfra.com/v1/openai/chat/completions",
            responses_url: Some("https://api.deepinfra.com/v1/responses"),
            models_url: Some("https://api.deepinfra.com/v1/openai/models"),
            accepts_reasoning_effort: true
        ),
        // 23. Fireworks AI
        service_row!(
            id: "fireworksai",
            display_name: "Fireworks AI",
            prefix: "fireworksai",
            api_key_url: Some("https://app.fireworks.ai/settings/users/api-keys"),
            chat_url: "https://api.fireworks.ai/inference/v1/chat/completions",
            responses_url: Some("https://api.fireworks.ai/inference/v1/responses"),
            models_url: Some("https://api.fireworks.ai/inference/v1/models"),
            default_model: Some("accounts/fireworks/models/deepseek-v4p1-flash-1214"),
            default_models: FIREWORKS_DEFAULTS,
            reasoning_request_mode: ReasoningRequestMode::ReasoningContent,
            responses_store: true,
            accepts_reasoning_effort: true
        ),
        // 24. OpenCode
        service_row!(
            id: "opencode",
            display_name: "OpenCode",
            prefix: "opencode",
            api_key_url: Some("https://opencode.ai/docs/zen/"),
            chat_url: "https://opencode.ai/zen/v1/chat/completions",
            responses_url: Some("https://opencode.ai/zen/v1/responses"),
            models_url: Some("https://opencode.ai/zen/v1/models"),
            reasoning_request_mode: ReasoningRequestMode::ReasoningContent
        ),
        // 25. Public AI
        service_row!(
            id: "publicai",
            display_name: "Public AI",
            prefix: "publicai",
            api_key_url: Some("https://platform.publicai.co"),
            protocol: ApiProtocol::ChatCompletions,
            chat_url: "https://api.publicai.co/v1/chat/completions",
            models_url: Some("https://api.publicai.co/v1/models"),
            default_model: Some("swiss-ai/apertus-v1.5-8b")
        ),
        // 26. AI Horde
        service_row!(
            id: "aihorde",
            display_name: "AI Horde",
            prefix: "aihorde",
            requires_api_key: false,
            supports_optional_api_key: true,
            protocol: ApiProtocol::ChatCompletions,
            chat_url: "https://oai.aihorde.net/v1/chat/completions",
            models_url: Some("https://oai.aihorde.net/v1/models"),
            supports_streaming: true
        ),
        // 27. Perplexity
        service_row!(
            id: "perplexity",
            display_name: "Perplexity",
            prefix: "perplexity",
            api_key_url: Some("https://console.perplexity.ai"),
            chat_url: "https://api.perplexity.ai/chat/completions",
            responses_url: Some("https://api.perplexity.ai/v1/responses"),
            default_model: Some("perplexity/sonar"),
            default_models: PERPLEXITY_DEFAULTS
        ),
        // 28. SambaNova
        service_row!(
            id: "sambanova",
            display_name: "SambaNova",
            prefix: "sambanova",
            api_key_url: Some("https://cloud.sambanova.ai/apis"),
            chat_url: "https://api.sambanova.ai/v1/chat/completions",
            responses_url: Some("https://api.sambanova.ai/v1/responses"),
            models_url: Some("https://api.sambanova.ai/v1/models"),
            default_model: Some("gpt-oss-120b"),
            responses_models: SAMBANOVA_RESPONSES_MODELS,
            accepts_reasoning_effort: true
        ),
        // 29. Meta AI
        service_row!(
            id: "meta",
            display_name: "Meta AI",
            prefix: "meta",
            api_key_url: Some("https://dev.meta.ai"),
            chat_url: "https://api.meta.ai/v1/chat/completions",
            responses_url: Some("https://api.meta.ai/v1/responses"),
            models_url: Some("https://api.meta.ai/v1/models"),
            default_model: Some("muse-ember-1.1"),
            default_models: META_DEFAULTS,
            supports_pdf: true,
            supports_images: true,
            reasoning_request_mode: ReasoningRequestMode::None,
            reasoning_summaries: true,
            responses_store: true,
            encrypted_reasoning_replay: true,
            message_phase: true,
            typed_assistant_replay: true,
            previous_response_id: true,
            default_responses_effort: Some("medium"),
            base_url_editable: true,
            responses_id_prefix: Some("resp_"),
            accepts_reasoning_effort: true,
            reasoning_effort_scale: ReasoningEffortScale::MetaMuseSpark13
        ),
        // 30. OpenAI-Compatible API
        service_row!(
            id: "openai-compatible",
            display_name: "OpenAI-Compatible API",
            prefix: "openai-compatible",
            requires_api_key: false,
            supports_optional_api_key: true,
            protocol: ApiProtocol::ChatCompletions,
            chat_url: "/chat/completions",
            models_url: Some("/models"),
            sort_models_by_id: true,
            accepts_reasoning_effort: true
        ),
        // 31. Local Model (native GGUF via llama-server on Windows)
        service_row!(
            id: "litert",
            display_name: "Local Model",
            prefix: "litert",
            requires_api_key: false,
            protocol: ApiProtocol::OnDevice,
            is_on_device: true,
            supports_streaming: true,
            base_url_editable: false
        ),
        // 32. Local CLI agent (bring your own Claude Code / Codex / … binary;
        // the instance Base URL field holds the command template, e.g.
        // `claude -p {prompt}` — without {prompt} the transcript goes to stdin)
        service_row!(
            id: "cli-agent",
            display_name: "Local CLI agent",
            prefix: "cliagent",
            requires_api_key: false,
            protocol: ApiProtocol::CliAgent,
            default_model: Some("cli"),
            supports_images: false,
            supports_streaming: true
        ),
    ]
}

/// Resolves a stored `serviceId` to its provider, falling back to `openai-compatible` on unknown IDs.
pub fn service_by_id(id: &str) -> ServiceDef {
    let services = all_services();
    services
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .unwrap_or_else(|| {
            services
                .into_iter()
                .find(|s| s.id == "openai-compatible")
                .expect("openai-compatible always present")
        })
}

/// Exact bare model IDs (lowercased, `provider/` prefix stripped) known to reject image parts
/// even when hosted on multimodal-capable endpoints such as Z.AI / OpenRouter.
pub const TEXT_ONLY_IMAGE_MODELS: &[&str] = &[
    "glm-4.6",
    "glm-4.6-air",
    "glm-4.5",
    "glm-4.5-air",
    "glm-4.5-air:free",
    "glm-4.5-x",
    "glm-4-plus",
    "glm-4-plus-0111",
    "glm-4-air",
    "glm-4-airx",
    "glm-4-long",
    "glm-4-flash",
    "glm-4-32b",
    "glm-z1-airx",
    "glm-z1-air",
    "glm-z1-flash",
    "glm-5",
    "glm5",
    "glm-5.1",
    "glm-5.2",
    "glm5.2",
    "glm-5.2-max",
    "glm-5.3",
    "glm5.3",
    "glm-5.3-max",
    "glm-5.3-flash",
    "glm-5-turbo",
    "glm-4.7",
    "glm4.7",
    "zai-glm-4.7",
    "glm-4.7-flash",
    "chatglm3-6b",
];

pub fn model_supports_images(model_id: &str) -> bool {
    let lower = model_id.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    if TEXT_ONLY_IMAGE_MODELS.contains(&bare) {
        return false;
    }
    if bare.starts_with("deepseek-flash") || bare.starts_with("deepseek-v4") {
        return true;
    }
    if lower.contains("vl") || lower.contains("vision") {
        return !lower.contains("text-only");
    }
    !(lower.contains("deepseek-chat")
        || lower.contains("deepseek-reasoner")
        || lower.contains("deepseek-v2")
        || lower.contains("deepseek-v3")
        || lower.contains("deepseek-r1")
        || lower.contains("text-only"))
}

fn is_api_version_segment(seg: &str) -> bool {
    let Some(rest) = seg.strip_prefix('v') else {
        return false;
    };
    let mut chars = rest.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_digit() {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '.')
}

fn path_for_overridden_host(path: &str) -> &str {
    let Some(scheme_end) = path.find("://") else {
        return path;
    };
    let after_scheme = &path[scheme_end + 3..];
    match after_scheme.find('/') {
        None => "/",
        Some(idx) => &after_scheme[idx..],
    }
}

/// Returns `true` when the target is an on-device engine (`litert`) or an OpenAI-compatible
/// server hosted on loopback (`localhost`, `127.0.0.1`, `::1`, `0.0.0.0` — e.g. Ollama, LM Studio,
/// vLLM, or an external `llama-server`).
pub fn is_local_endpoint(service: &ServiceDef, credentials: &ServiceCredentials) -> bool {
    if service.is_on_device {
        return true;
    }
    let raw = credentials.base_url.trim();
    if raw.is_empty() {
        return false;
    }
    let candidate = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("http://{raw}")
    };
    let Ok(parsed) = url::Url::parse(&candidate) else {
        return false;
    };
    match parsed.host_str() {
        Some(host) => {
            let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
            h == "localhost"
                || h == "127.0.0.1"
                || h == "::1"
                || h == "0.0.0.0"
                || h.starts_with("127.")
        }
        None => false,
    }
}

pub fn resolve_url(service: &ServiceDef, credentials: &ServiceCredentials, path: &str) -> String {
    let base_url = credentials.base_url.trim();
    if base_url.is_empty() {
        return if service.id == "openai-compatible" {
            format!(
                "{}{}",
                DEFAULT_OPENAI_COMPATIBLE_BASE_URL.trim_end_matches('/'),
                path
            )
        } else {
            path.to_string()
        };
    }
    let base = base_url.trim_end_matches('/');
    let rewritten = path_for_overridden_host(path);
    let version = base.rsplit('/').next().unwrap_or("");
    let deduped = if !version.is_empty()
        && is_api_version_segment(version)
        && rewritten.starts_with(&format!("/{version}/"))
    {
        &rewritten[version.len() + 1..]
    } else {
        rewritten
    };
    format!("{base}{deduped}")
}

/// A managed route always speaks Chat Completions (`api.gestu.ca/v1` fronts `/chat/completions`).
pub fn should_use_responses(service: &ServiceDef, credentials: &ServiceCredentials) -> bool {
    if credentials.is_managed_route || credentials.is_free_managed_route {
        return false;
    }
    if service.protocol != ApiProtocol::Responses {
        return false;
    }
    service.responses_models.is_empty()
        || service
            .responses_models
            .contains(&credentials.model_id.as_str())
}

pub fn responses_endpoint(service: &ServiceDef, credentials: &ServiceCredentials) -> String {
    if let Some(configured) = service.responses_url {
        return resolve_url(service, credentials, configured);
    }
    let chat = resolve_url(service, credentials, service.chat_url);
    let base = chat
        .strip_suffix("/chat/completions")
        .unwrap_or(&chat)
        .trim_end_matches('/');
    format!("{base}/responses")
}

pub fn accepts_thinking_disable_toggle(service_id: &str, model_id: &str) -> bool {
    // DeepSeek's `thinking: disabled` switch is its own control on its own endpoint, so it only
    // rides on a request DeepSeek itself answers for a model that understands it (Android parity).
    service_id == "deepseek" && remaps_thinking_effort(model_id)
}

/// Fetches available model IDs from a provider, falling back to pinned `default_models` on failure or missing URL.
pub async fn fetch_models(
    client: &Client,
    service: &ServiceDef,
    credentials: &ServiceCredentials,
) -> Result<Vec<RemoteModelInfo>, LlmError> {
    if service.is_on_device {
        let discovered =
            crate::local_llama::discover_gguf_models(&crate::local_llama::default_models_dir());
        return Ok(discovered
            .into_iter()
            .map(|m| {
                let mb = m.size_bytes / (1024 * 1024);
                let subtitle = match m.quantization {
                    Some(q) => format!("{q} · {mb} MiB"),
                    None => format!("GGUF · {mb} MiB"),
                };
                RemoteModelInfo { id: m.id, subtitle }
            })
            .collect());
    }

    let pinned = || -> Vec<RemoteModelInfo> {
        let mut items: Vec<RemoteModelInfo> = service
            .default_models
            .iter()
            .map(|m| RemoteModelInfo {
                id: m.id.to_string(),
                subtitle: m.subtitle.to_string(),
            })
            .collect();
        if items.is_empty()
            && let Some(def) = service.default_model
        {
            items.push(RemoteModelInfo {
                id: def.to_string(),
                subtitle: service.display_name.to_string(),
            });
        }
        items
    };

    let Some(models_url) = service.models_url else {
        if service.protocol == ApiProtocol::GeminiGenerateContent {
            if credentials.api_key.trim().is_empty() {
                return Ok(pinned());
            }
            let base = credentials.base_url.trim().trim_end_matches('/');
            let url = if base.is_empty() {
                service.chat_url.trim_end_matches('/').to_owned()
            } else if base.ends_with("/models") {
                base.to_owned()
            } else {
                format!("{base}/models")
            };
            let resp = client
                .get(url)
                .header("x-goog-api-key", credentials.api_key.trim())
                .send()
                .await?;
            if !resp.status().is_success() {
                return Err(LlmError::from_status(
                    resp.status().as_u16(),
                    resp.text().await.unwrap_or_default(),
                ));
            }
            let val: serde_json::Value = resp.json().await?;
            let mut list = Vec::new();
            if let Some(arr) = val.get("models").and_then(|v| v.as_array()) {
                for m in arr {
                    let Some(raw_name) = m.get("name").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let id = raw_name.strip_prefix("models/").unwrap_or(raw_name);
                    let methods = m
                        .get("supportedGenerationMethods")
                        .and_then(|v| v.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str())
                                .any(|s| s == "generateContent")
                        })
                        .unwrap_or(true);
                    if !methods {
                        continue;
                    }
                    let subtitle = m
                        .get("displayName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    list.push(RemoteModelInfo {
                        id: id.to_string(),
                        subtitle,
                    });
                }
            }
            return Ok(if list.is_empty() { pinned() } else { list });
        }
        return Ok(pinned());
    };

    let url = resolve_url(service, credentials, models_url);
    debug!(service = service.id, %url, "fetching models");

    let mut req = client.get(&url);
    let key = credentials.api_key.trim();
    if service.protocol == ApiProtocol::AnthropicMessages {
        if key.is_empty() {
            return Err(LlmError::InvalidApiKey(
                "Anthropic API key is empty".to_string(),
            ));
        }
        req = req
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01");
    } else if !key.is_empty() {
        req = req.bearer_auth(key);
    } else if service.requires_api_key && !service.supports_optional_api_key {
        return Ok(pinned());
    }

    let resp = req.send().await?;
    let status = resp.status().as_u16();
    if !resp.status().is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(LlmError::from_status(status, body));
    }

    let val: serde_json::Value = resp.json().await?;
    let items_slice: Vec<serde_json::Value> = if service.models_response_is_array {
        val.as_array().cloned().unwrap_or_default()
    } else {
        val.get("data")
            .and_then(|d| d.as_array())
            .cloned()
            .unwrap_or_default()
    };

    let mut models = Vec::new();
    for item in items_slice {
        if service.filter_active_strictly
            && item.get("active").and_then(|v| v.as_bool()) != Some(true)
        {
            continue;
        }
        if service.filter_by_model_type
            && let Some(mtype) = item.get("type").and_then(|v| v.as_str())
            && !matches!(mtype, "chat" | "language")
        {
            continue;
        }
        let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let subtitle = item
            .get("display_name")
            .or_else(|| item.get("name"))
            .or_else(|| item.get("owned_by"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        models.push(RemoteModelInfo {
            id: id.to_string(),
            subtitle,
        });
    }
    if service.sort_models_by_id {
        models.sort_by(|a, b| a.id.cmp(&b.id));
    }
    if models.is_empty() {
        Ok(pinned())
    } else {
        Ok(models)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_byok_service_imposes_artificial_input_token_cap() {
        for svc in all_services() {
            assert!(
                svc.request_input_token_limit.is_none(),
                "BYOK service '{}' must not impose an artificial input token cap (got {:?})",
                svc.id,
                svc.request_input_token_limit
            );
        }
    }

    #[test]
    fn meta_muse_catalog_defaults_to_ember_1_1_and_removes_retired_contributors() {
        let meta = service_by_id("meta");
        assert_eq!(meta.default_model, Some("muse-ember-1.1"));
        assert_eq!(meta.default_models[0].id, "muse-ember-1.1");
        assert_eq!(meta.default_models[0].subtitle, "Muse Ember 1.1");
        assert!(
            !meta
                .default_models
                .iter()
                .any(|m| m.id.contains("-contributor")),
            "retired Dec 16 contributor IDs must be removed from META_DEFAULTS"
        );
        assert!(meta.default_models.iter().any(|m| m.id == "muse-ember-1.0"));
        assert!(meta.default_models.iter().any(|m| m.id == "muse-spark-1.3"));
        assert!(meta.default_models.iter().any(|m| m.id == "muse-wonder-1.0"));

        let fw = service_by_id("fireworksai");
        assert!(
            fw.default_models
                .iter()
                .any(|m| m.id == "accounts/fireworks/models/muse-spark-open"),
            "Fireworks defaults must include muse-spark-open"
        );

        let or = service_by_id("openrouter");
        assert!(or.default_models.iter().any(|m| m.id == "meta/muse-ember-1.1"));
        assert!(or.default_models.iter().any(|m| m.id == "meta/muse-spark-open"));
        assert!(or.default_models.iter().any(|m| m.id == "meta/muse-glimmer-1.5"));
    }

    #[test]
    fn model_supports_images_allows_deepseek_v4_and_rejects_legacy_text_only_deepseek() {
        for multimodal in [
            "deepseek-flash",
            "deepseek-v4",
            "deepseek-v4-pro-0813",
            "deepseek/deepseek-v4.1-flash-1214",
            "deepseek/deepseek-v4.1-flash-1017",
            "accounts/fireworks/models/deepseek-v4p1-flash-1214",
            "accounts/fireworks/models/deepseek-v4p1-flash-1017",
            "deepseek-ai/DeepSeek-V4.1-Flash-1214",
            "deepseek-ai/DeepSeek-V4.1-Flash-1214-fast",
            "deepseek-ai/DeepSeek-V4.1-Flash-1017",
            "muse-ember-1.1",
            "meta/muse-glimmer-1.5",
        ] {
            assert!(
                model_supports_images(multimodal),
                "expected multimodal image support for '{multimodal}'"
            );
        }
        for text_only in [
            "deepseek-chat",
            "deepseek-reasoner",
            "deepseek-v2",
            "deepseek-v2.5",
            "deepseek-v3",
            "deepseek-v3-0324",
            "deepseek-r1",
            "deepseek-r1-0528",
            "vendor/model-text-only",
        ] {
            assert!(
                !model_supports_images(text_only),
                "expected legacy text-only rejection for '{text_only}'"
            );
        }
    }

    #[test]
    fn deepseek_v4_1_flash_1214_catalog_entries_and_1017_backward_compat() {
        // DeepSeek Platform: `deepseek-flash` serves DeepSeek-V4.1-Flash-1214 (Computer Use ready).
        let ds = service_by_id("deepseek");
        assert_eq!(ds.default_model, Some("deepseek-flash"));
        assert_eq!(ds.default_models[0].id, "deepseek-flash");
        assert!(ds.default_models[0].subtitle.contains("DeepSeek-V4.1-Flash-1214"));
        assert!(ds.default_models[0].subtitle.contains("Computer Use"));

        // OpenRouter: exposes `deepseek/deepseek-v4.1-flash-1214`.
        let or = service_by_id("openrouter");
        let or_ds = or
            .default_models
            .iter()
            .find(|m| m.id == "deepseek/deepseek-v4.1-flash-1214")
            .expect("OpenRouter defaults must include deepseek/deepseek-v4.1-flash-1214");
        assert!(or_ds.subtitle.contains("DeepSeek-V4.1-Flash-1214"));

        // Fireworks AI: defaults to `accounts/fireworks/models/deepseek-v4p1-flash-1214`.
        let fw = service_by_id("fireworksai");
        assert_eq!(
            fw.default_model,
            Some("accounts/fireworks/models/deepseek-v4p1-flash-1214")
        );
        assert_eq!(
            fw.default_models[0].id,
            "accounts/fireworks/models/deepseek-v4p1-flash-1214"
        );
        assert!(
            !fw.default_models
                .iter()
                .any(|m| m.id.ends_with("-1017")),
            "Fireworks defaults must promote 1214 over stale 1017"
        );

        // Together AI: enables Responses API for 1214, 1214-fast, and keeps 1017 backward-compatible.
        let together = service_by_id("together");
        for model in [
            "deepseek-ai/DeepSeek-V4.1-Flash-1214",
            "deepseek-ai/DeepSeek-V4.1-Flash-1214-fast",
            "deepseek-ai/DeepSeek-V4.1-Flash-1017",
        ] {
            let creds = ServiceCredentials {
                model_id: model.to_string(),
                ..Default::default()
            };
            assert!(
                should_use_responses(&together, &creds),
                "Together must route '{model}' through Responses API"
            );
        }

        // Effort remapping, scale, and vision stay backward-compatible for 1214, 1017, and deepseek-flash.
        for (svc, model) in [
            ("deepseek", "deepseek-flash"),
            ("openrouter", "deepseek/deepseek-v4.1-flash-1214"),
            ("openrouter", "deepseek/deepseek-v4.1-flash-1017"),
            ("fireworksai", "accounts/fireworks/models/deepseek-v4p1-flash-1214"),
            ("fireworksai", "accounts/fireworks/models/deepseek-v4p1-flash-1017"),
            ("together", "deepseek-ai/DeepSeek-V4.1-Flash-1214"),
            ("together", "deepseek-ai/DeepSeek-V4.1-Flash-1017"),
        ] {
            assert!(remaps_thinking_effort(model), "{svc}/{model}");
            assert!(model_supports_images(model), "{svc}/{model}");
            assert_eq!(
                ReasoningEffortScale::for_service_and_model(svc, model),
                ReasoningEffortScale::DeepSeekV4,
                "{svc}/{model}"
            );
        }
        assert!(accepts_thinking_disable_toggle("deepseek", "deepseek-flash"));
        assert!(!accepts_thinking_disable_toggle(
            "openrouter",
            "deepseek/deepseek-v4.1-flash-1214"
        ));
    }

    #[test]
    fn reasoning_effort_scale_matches_all_meta_muse_and_glimmer_1_5_models() {
        for (svc, model) in [
            ("meta", "muse-ember-1.1"),
            ("meta", "muse-ember-1.0"),
            ("openrouter", "meta/muse-ember-1.1"),
            ("meta", "muse-spark-1.3"),
            ("fireworksai", "accounts/fireworks/models/muse-spark-open"),
            ("openrouter", "meta/muse-spark-open"),
            ("meta", "muse-wonder-1.0"),
            ("openrouter", "meta/muse-wonder"),
        ] {
            let scale = ReasoningEffortScale::for_service_and_model(svc, model);
            assert_eq!(scale, ReasoningEffortScale::MetaMuseSpark13, "{svc}/{model}");
            assert_eq!(scale.minimal(), "minimal");
            assert_eq!(scale.low(), "low");
            assert_eq!(scale.medium(), "medium");
            assert_eq!(scale.high(), "high");
            assert_eq!(scale.xhigh(), Some("xhigh"));
            assert_eq!(scale.max(), Some("max"));
            assert!(!scale.supports_off());
            assert!(scale.has_distinct_medium());
        }

        for (svc, model) in [
            ("openrouter", "meta/muse-glimmer-1.5"),
            ("deepinfra", "meta-models/Muse-Glimmer-1.5-30B"),
        ] {
            let scale = ReasoningEffortScale::for_service_and_model(svc, model);
            assert_eq!(
                scale,
                ReasoningEffortScale::MetaMuseGlimmer15,
                "{svc}/{model}"
            );
            assert_eq!(scale.minimal(), "low");
            assert_eq!(scale.xhigh(), Some("xhigh"));
            assert_eq!(scale.max(), Some("xhigh"));
            assert!(scale.supports_off());
        }

        let ds = ReasoningEffortScale::for_service_and_model("deepseek", "deepseek-v4");
        assert_eq!(ds, ReasoningEffortScale::DeepSeekV4);
        assert_eq!(ds.minimal(), "low");
        assert_eq!(ds.medium(), "high");
        assert_eq!(ds.max(), Some("max"));
        assert!(!ds.has_distinct_medium());
    }
}
