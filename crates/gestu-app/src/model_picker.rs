//! The composer's model and thinking pickers: which answerer handles the next turn, and how
//! deeply it reasons.
//!
//! Cloud providers are configured instances; local models are `.gguf`, `.basalt`, and HuggingFace
//! SafeTensors directories found in the app's models folder and in user-added model folders (read
//! in place, never copied). Picking a local model makes the on-device instance current, points it
//! at that path and starts loading it in the background, so the first message does not pay the
//! whole load time.

use crate::turn_runtime::{lock_recover, read_recover, write_recover};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gestu_llm::catalog::{
    ApiProtocol, ReasoningEffortScale, ReasoningRequestMode, accepts_thinking_disable_toggle,
    service_by_id,
};
use gestu_llm::local_llama::{
    LocalEngineState, LocalLlamaEngine, LocalModelEntry, is_gguf_extension, local_thinking_budget,
};
use gestu_llm::local_models::{
    LocalModelFormat, discover_all_local_models_in, is_basalt_extension,
};
use gestu_llm::stream::ThinkingDepth;
use gestu_storage::models::{LocalEngineLaunchConfig, ServiceInstance};

use crate::state::{AppController, UiNotification};

/// The service id of the on-device (llama-server) provider.
pub const LOCAL_SERVICE_ID: &str = "litert";

/// How long a folder scan is reused before the disk is walked again.
const MODEL_SCAN_TTL: Duration = Duration::from_secs(8);

struct ModelScanCache {
    at: Instant,
    key: Vec<PathBuf>,
    entries: Vec<LocalModelEntry>,
}

static MODEL_SCAN: Mutex<Option<ModelScanCache>> = Mutex::new(None);
static MODEL_SCAN_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// Folders that commonly hold `.gguf` files and are not yet model folders, with how many
/// models each holds. Filled once in the background at startup.
static SUGGESTED_FOLDERS: Mutex<Vec<(String, usize)>> = Mutex::new(Vec::new());

/// Local models across the engine's folders, reusing a scan younger than [`MODEL_SCAN_TTL`]
/// for the same folder set. When a cached scan expires on the same folder set, returns the last
/// known entries immediately and refreshes asynchronously off the UI thread so paint never stalls.
pub fn cached_local_models(llama: &LocalLlamaEngine) -> Vec<LocalModelEntry> {
    let cfg = llama.config();
    let mut key = vec![cfg.effective_models_dir()];
    key.extend(cfg.extra_model_dirs.iter().cloned());
    let stale_hit = {
        let guard = lock_recover(&MODEL_SCAN);
        if let Some(c) = guard.as_ref()
            && c.key == key
        {
            if c.at.elapsed() < MODEL_SCAN_TTL {
                return c.entries.clone();
            }
            Some(c.entries.clone())
        } else {
            None
        }
    };
    if let Some(entries) = stale_hit {
        if !MODEL_SCAN_IN_FLIGHT.swap(true, Ordering::AcqRel) {
            let llama_bg = llama.clone();
            std::thread::spawn(move || {
                let fresh = llama_bg.discover_model_entries();
                *lock_recover(&MODEL_SCAN) = Some(ModelScanCache {
                    at: Instant::now(),
                    key,
                    entries: fresh,
                });
                MODEL_SCAN_IN_FLIGHT.store(false, Ordering::Release);
            });
        }
        return entries;
    }
    let entries = llama.discover_model_entries();
    *lock_recover(&MODEL_SCAN) = Some(ModelScanCache {
        at: Instant::now(),
        key,
        entries: entries.clone(),
    });
    entries
}

/// Drops the cached scan so the next read walks the folders again.
pub fn invalidate_model_scan() {
    *lock_recover(&MODEL_SCAN) = None;
}

/// Places people usually keep local models (`.gguf`, `.basalt`, SafeTensors): `<drive>:\Models`
/// (and a few spellings) on every drive, Downloads, and the LM Studio / GPT4All libraries.
fn candidate_model_folders() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for letter in b'C'..=b'Z' {
        let root = PathBuf::from(format!("{}:\\", letter as char));
        if !root.exists() {
            continue;
        }
        for sub in [
            "Models",
            "LLM",
            "LLMs",
            "AI\\Models",
            "GGUF",
            "Basalt",
            "SafeTensors",
        ] {
            out.push(root.join(sub));
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        let home = PathBuf::from(home);
        for sub in [
            "Downloads",
            "models",
            ".lmstudio\\models",
            ".cache\\lm-studio\\models",
            "AppData\\Local\\nomic.ai\\GPT4All",
        ] {
            out.push(home.join(sub));
        }
    }
    out
}

/// Counts all discoverable local models (`.gguf`, `.basalt`, and SafeTensors directories) in `dir`.
pub fn count_local_models_in_dir(dir: &Path) -> usize {
    if !dir.is_dir() {
        return 0;
    }
    discover_all_local_models_in(&dir.join("__none__"), &[dir.to_path_buf()]).len()
}

/// Scans [`candidate_model_folders`] once, off the UI thread.
pub fn start_model_folder_suggestions(
    llama: Arc<LocalLlamaEngine>,
    ui_tx: tokio::sync::mpsc::UnboundedSender<UiNotification>,
) {
    std::thread::spawn(move || {
        let cfg = llama.config();
        let mut found = Vec::new();
        for dir in candidate_model_folders() {
            if !dir.is_dir() || cfg.extra_model_dirs.iter().any(|d| same_file(d, &dir)) {
                continue;
            }
            let n = count_local_models_in_dir(&dir);
            if n > 0 {
                found.push((dir.to_string_lossy().into_owned(), n));
            }
        }
        *lock_recover(&SUGGESTED_FOLDERS) = found;
        let _ = ui_tx.send(UiNotification::Refresh);
    });
}

/// What a picker row selects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelChoiceKind {
    /// A configured cloud (or managed) provider instance.
    Instance(String),
    /// A `.gguf` file run by the local engine.
    LocalFile(PathBuf),
}

/// One row of the composer's model picker.
#[derive(Debug, Clone)]
pub struct ModelChoice {
    pub kind: ModelChoiceKind,
    pub title: String,
    pub subtitle: String,
    pub active: bool,
}

/// The local engine as the composer shows it.
#[derive(Debug, Clone, PartialEq)]
pub enum LocalEngineBadge {
    /// No local model is current, or nothing is loaded yet and nothing is loading.
    Idle,
    /// The model is loading; seconds elapsed so far.
    Loading(u64),
    /// Loaded and serving; last measured generation speed, if any.
    Ready(Option<f64>),
    /// The last load or turn failed.
    Error(String),
}

/// The thinking picker for the model in force.
#[derive(Debug, Clone)]
pub struct ThinkingMenu {
    /// The level in force, as the provider will actually serve it.
    pub current: ThinkingDepth,
    /// The levels this model can be asked for, in menu order.
    pub options: Vec<ThinkingDepth>,
    /// False when the provider decides its own reasoning and would ignore or refuse a level.
    pub adjustable: bool,
    /// True for the local engine, where levels are thinking-token budgets.
    pub is_local: bool,
}

/// Short label for a level, as the composer chip and menu show it.
pub fn thinking_label(depth: ThinkingDepth) -> &'static str {
    match depth {
        ThinkingDepth::Default => "Auto",
        ThinkingDepth::Off => "Off",
        ThinkingDepth::Low => "Low",
        ThinkingDepth::Medium => "Medium",
        ThinkingDepth::High => "High",
        ThinkingDepth::Max => "Max",
    }
}

/// One-line explanation under each level in the menu.
pub fn thinking_hint(depth: ThinkingDepth, is_local: bool) -> String {
    if is_local {
        return match depth {
            ThinkingDepth::Default => "The model's own default".into(),
            ThinkingDepth::Off => "Answer directly, no thinking".into(),
            ThinkingDepth::Max => "Think as long as it needs".into(),
            d => format!(
                "Think up to {} tokens",
                local_thinking_budget(d)
                    .map(format_tokens)
                    .unwrap_or_default()
            ),
        };
    }
    match depth {
        ThinkingDepth::Default => "Let the provider decide".into(),
        ThinkingDepth::Off => "Switch reasoning off".into(),
        ThinkingDepth::Low => "Quick, light reasoning".into(),
        ThinkingDepth::Medium => "Balanced".into(),
        ThinkingDepth::High => "Deeper reasoning, slower".into(),
        ThinkingDepth::Max => "The deepest tier this model offers".into(),
    }
}

fn format_tokens(n: u32) -> String {
    if n >= 1_000 && n % 1_024 == 0 {
        format!("{}k", n / 1_024)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Human-readable byte size for local model weights (`7.7 GB`, `650 MB`, etc.).
pub fn format_model_size(bytes: u64) -> String {
    const GIB: f64 = 1_073_741_824.0;
    const MIB: f64 = 1_048_576.0;
    const KIB: f64 = 1_024.0;
    if bytes as f64 >= GIB {
        format!("{:.1} GB", bytes as f64 / GIB)
    } else if bytes as f64 >= MIB {
        format!("{:.0} MB", bytes as f64 / MIB)
    } else if bytes > 0 {
        format!("{:.0} KB", (bytes as f64 / KIB).max(1.0))
    } else {
        "0 B".into()
    }
}

/// Formats a picker row's subtitle with crisp format badge (`GGUF` / `BASALT` / `HF`),
/// quantization tag (`Q2_0`, `NVFP4`, etc.), human-readable weight size, vision badge, and folder.
pub fn format_local_model_subtitle(entry: &LocalModelEntry) -> String {
    let badge = entry.model_format().badge();
    let mut parts: Vec<String> = vec![badge.to_string()];
    if let Some(quant) = entry
        .quantization
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty() && !q.eq_ignore_ascii_case(badge))
    {
        parts.push(quant.to_string());
    }
    parts.push(format_model_size(entry.size_bytes));
    if entry.supports_vision {
        parts.push("vision".into());
    }
    if let Some(dir) = entry.file_path.as_deref().and_then(Path::parent) {
        let disp = dir.display().to_string();
        if !disp.is_empty() {
            parts.push(disp);
        }
    }
    parts.join(" · ")
}

/// The display name of a local model selector (a `.gguf`/`.basalt` file, SafeTensors directory,
/// or a `custom-` id).
pub fn local_model_display_name(selector: &str) -> String {
    let trimmed = selector.trim().trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return "No model selected".into();
    }
    let p = Path::new(trimmed);
    let raw_name = if p.is_dir() || (!is_gguf_extension(trimmed) && !is_basalt_extension(trimmed)) {
        p.file_name().and_then(|s| s.to_str()).unwrap_or(trimmed)
    } else {
        p.file_stem().and_then(|s| s.to_str()).unwrap_or(trimmed)
    };
    raw_name
        .strip_prefix(gestu_llm::local_llama::CUSTOM_MODEL_ID_PREFIX)
        .unwrap_or(raw_name)
        .to_string()
}

fn same_file(a: &Path, b: &Path) -> bool {
    let ca = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

impl AppController {
    /// The configured instance that answers the next turn, and whether it runs on this PC.
    pub fn active_is_local(&self) -> bool {
        self.active_service_instance()
            .is_some_and(|i| service_by_id(&i.service_id).is_on_device)
    }

    /// Discovery lists options. Only an explicit selection can launch a server.
    pub fn selected_local_model(&self) -> String {
        let selected = self
            .settings
            .local_engine_launch_config()
            .selected_local_model_id;
        if !selected.trim().is_empty() {
            return selected;
        }
        self.active_service_instance()
            .filter(|i| service_by_id(&i.service_id).is_on_device)
            .map(|i| self.settings.instance_effective_model_id(&i.instance_id))
            .unwrap_or_default()
    }

    /// Folders found to hold `.gguf` files that are not model folders yet.
    pub fn suggested_model_folders(&self) -> Vec<(String, usize)> {
        let added = self.model_folders();
        lock_recover(&SUGGESTED_FOLDERS)
            .iter()
            .filter(|(dir, _)| {
                !added
                    .iter()
                    .any(|a| same_file(Path::new(a), Path::new(dir)))
            })
            .cloned()
            .collect()
    }

    /// The on-disk `.gguf`, `.basalt`, or SafeTensors directory path the local selector resolves to.
    pub fn selected_local_model_path(&self) -> Option<PathBuf> {
        let sel = self.selected_local_model();
        let trimmed = sel.trim().trim_end_matches(['\\', '/']);
        if trimmed.is_empty() {
            return None;
        }
        let direct = PathBuf::from(trimmed);
        if LocalModelFormat::detect_from_path(&direct).is_some() {
            return Some(direct);
        }
        self.list_local_gguf_models()
            .into_iter()
            .find(|m| {
                m.id.eq_ignore_ascii_case(trimmed)
                    || m.file_name.eq_ignore_ascii_case(trimmed)
                    || m.display_name.eq_ignore_ascii_case(trimmed)
                    || m.file_path
                        .as_deref()
                        .is_some_and(|p| same_file(p, &direct))
            })
            .and_then(|m| m.file_path)
    }

    pub(crate) fn voice_route_summary(&self) -> String {
        let chat = match self.active_service_instance() {
            None => "No chat model".to_string(),
            Some(_) if self.active_is_local() => {
                if !self.local_chat_selected() {
                    "Local chat paused".into()
                } else {
                    format!("Local chat · {}", self.chat_readiness())
                }
            }
            Some(i) => format!("{} · {}", self.text_route(&i), self.instance_titles(&i).0),
        };
        format!("Local speech recognition and playback · Direct to chat · Chat text → {chat}")
    }

    fn text_route(&self, i: &ServiceInstance) -> &'static str {
        let base = self.settings.instance_base_url(&i.instance_id);
        let base = if base.trim().is_empty() {
            service_by_id(&i.service_id).default_base_url()
        } else {
            base
        };
        if gestu_llm::engine::is_loopback_url(&base)
            && !self.free_cloud.is_managed_instance(&i.instance_id)
            && i.instance_id != gestu_llm::pro::PAID_MANAGED_INSTANCE_ID
        {
            "Loopback"
        } else {
            "External service"
        }
    }

    fn chat_readiness(&self) -> &'static str {
        match self.local_engine_badge() {
            LocalEngineBadge::Idle => "Idle",
            LocalEngineBadge::Loading(_) => "Loading",
            LocalEngineBadge::Ready(_) => "Ready",
            LocalEngineBadge::Error(_) => "Load failed",
        }
    }

    pub fn model_choices(&self) -> (Vec<ModelChoice>, Vec<ModelChoice>) {
        let active = self.active_service_instance();
        let active_id = active
            .as_ref()
            .map(|i| i.instance_id.clone())
            .unwrap_or_default();
        let local_active = self.active_is_local();

        let cloud = self
            .settings
            .configured_service_instances()
            .into_iter()
            .filter(|i| !service_by_id(&i.service_id).is_on_device && self.can_select_provider(i))
            .map(|inst| {
                let (title, provider) = self.instance_titles(&inst);
                let service = service_by_id(&inst.service_id);
                let iid = &inst.instance_id;
                let managed = self.free_cloud.is_managed_instance(iid)
                    || iid == gestu_llm::pro::PAID_MANAGED_INSTANCE_ID;
                let subscription =
                    gestu_llm::subscription_auth::subscription_instance_display_name(iid).is_some();
                let readiness = "Configured";
                let model = self.settings.instance_effective_model_id(iid);
                let rate = if managed || subscription {
                    "Plan limits apply".into()
                } else if let Some(p) = gestu_llm::pricing::price_for(&inst.service_id, &model) {
                    format!(
                        "Est. ${} in / ${} out per 1M tokens",
                        p.input_per_million, p.output_per_million
                    )
                } else {
                    "Rate unknown".into()
                };
                let mut capabilities = vec!["text"];
                if service.supports_images && gestu_llm::catalog::model_supports_images(&model) {
                    capabilities.push("images");
                }
                if service.supports_pdf {
                    capabilities.push("PDF");
                }
                let subtitle = format!(
                    "{provider} · {} · {readiness}\nService supports {} · {rate}",
                    self.text_route(&inst),
                    capabilities.join(", ")
                );
                ModelChoice {
                    active: inst.instance_id == active_id,
                    kind: ModelChoiceKind::Instance(inst.instance_id),
                    title,
                    subtitle,
                }
            })
            .collect();

        let selected_path = self.selected_local_model_path();
        let local = self
            .list_local_gguf_models()
            .into_iter()
            .filter_map(|m: LocalModelEntry| {
                let path = m.file_path.clone()?;
                let is_sel = selected_path
                    .as_deref()
                    .is_some_and(|p| same_file(p, &path));
                let state = if local_active && is_sel && self.local_chat_selected() {
                    self.chat_readiness()
                } else {
                    "On disk"
                };
                let subtitle = format!(
                    "On device · {state} · No API charge\n{}",
                    format_local_model_subtitle(&m)
                );
                Some(ModelChoice {
                    active: local_active && is_sel,
                    kind: ModelChoiceKind::LocalFile(path),
                    title: m.display_name,
                    subtitle,
                })
            })
            .collect();
        (cloud, local)
    }

    /// `(title, subtitle)` for a cloud instance row: the model is the title, the provider the
    /// caption; managed routes read as their tier.
    pub fn instance_titles(&self, inst: &ServiceInstance) -> (String, String) {
        if self.free_cloud.is_managed_instance(&inst.instance_id) {
            return ("Gestu Cloud (Free)".into(), self.free_cloud.status_label());
        }
        if inst.instance_id == gestu_llm::subscription_auth::OPENAI_SIWC_INSTANCE_ID {
            let model = self.settings.instance_effective_model_id(&inst.instance_id);
            let title = if model.is_empty() {
                gestu_llm::subscription_auth::OPENAI_SIWC_DEFAULT_MODEL.to_string()
            } else {
                model
            };
            let ident = gestu_llm::subscription_auth::load_openai_siwc_session(&self.settings)
                .map(|s| s.display_identity())
                .unwrap_or_else(|| "ChatGPT OAuth".into());
            return (title, format!("ChatGPT Subscription · {ident}"));
        }
        if let Some(sub_label) =
            gestu_llm::subscription_auth::subscription_instance_display_name(&inst.instance_id)
        {
            return (sub_label.to_string(), "Official CLI Subscription".into());
        }
        let provider = self.pro_manager.display_name_for_instance(inst);
        let svc = service_by_id(&inst.service_id);
        if self
            .pro_manager
            .managed_base_url_for_instance(inst)
            .is_some()
        {
            return ("Pro Tier".into(), provider);
        }
        let model = self.settings.instance_effective_model_id(&inst.instance_id);
        let model = if model.is_empty() {
            svc.default_model.unwrap_or(svc.display_name).to_string()
        } else {
            model
        };
        (model, provider)
    }

    /// Makes a cloud instance current.
    pub fn select_service_instance(&self, instance_id: &str) {
        if !self
            .settings
            .configured_service_instances()
            .iter()
            .any(|i| i.instance_id == instance_id && self.can_select_provider(i))
        {
            let _ = self.ui_tx.send(UiNotification::StatusMessage(
                "Enable this provider and complete its setup in Services first.".into(),
            ));
            return;
        }
        if self.free_cloud.is_managed_instance(instance_id) {
            self.select_free_cloud();
            return;
        }
        self.settings.set_current_service_id(instance_id);
        self.chat_model_changed();
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    /// The on-device instance, creating one if none is configured.
    fn ensure_local_instance(&self) -> ServiceInstance {
        if let Some(inst) = self
            .settings
            .configured_service_instances()
            .into_iter()
            .find(|i| service_by_id(&i.service_id).is_on_device)
        {
            return inst;
        }
        self.add_service_instance(LOCAL_SERVICE_ID)
    }

    /// Points chat at a local model (`.gguf`, `.basalt`, or SafeTensors directory) and starts loading it.
    pub fn select_local_model(self: &Arc<Self>, path: &Path) {
        let selector = path
            .to_string_lossy()
            .trim()
            .trim_end_matches(['\\', '/'])
            .to_string();
        if selector.is_empty() {
            return;
        }
        let inst = self.ensure_local_instance();
        self.settings
            .set_instance_use_custom_model(&inst.instance_id, false);
        self.settings
            .set_instance_model_id(&inst.instance_id, &selector);
        self.settings.set_current_service_id(&inst.instance_id);
        self.update_local_engine_config(|cfg| cfg.selected_local_model_id = selector.clone());
        self.chat_model_changed();
    }

    /// Saves a change to the local engine configuration and applies it to the live engine.
    pub fn update_local_engine_config(&self, f: impl FnOnce(&mut LocalEngineLaunchConfig)) {
        let mut cfg = self.settings.local_engine_launch_config();
        f(&mut cfg);
        self.settings.set_local_engine_launch_config(&cfg);
        self.reload_local_llama_config();
        invalidate_model_scan();
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    /// The folders searched in place for `.gguf` models.
    pub fn model_folders(&self) -> Vec<String> {
        self.settings.local_engine_launch_config().model_folders
    }

    pub fn add_model_folder(&self, folder: &Path) {
        let folder = folder.to_string_lossy().into_owned();
        self.update_local_engine_config(|cfg| cfg.model_folders.push(folder));
    }

    pub fn remove_model_folder(&self, folder: &str) {
        let folder = folder.to_string();
        self.update_local_engine_config(|cfg| {
            cfg.model_folders
                .retain(|f| !f.eq_ignore_ascii_case(&folder));
        });
    }

    /// The local engine's state for the composer, when a local model is current.
    pub fn local_engine_badge(&self) -> LocalEngineBadge {
        if !self.active_is_local() {
            return LocalEngineBadge::Idle;
        }
        let status = self.local_llama.status_snapshot();
        if !self.local_chat_selected() {
            return LocalEngineBadge::Idle;
        }
        if let Some(elapsed) = self.local_load_elapsed() {
            return LocalEngineBadge::Loading(elapsed);
        }
        if let Some(reason) = self.local_load_issue() {
            return LocalEngineBadge::Error(reason);
        }
        match status.state {
            LocalEngineState::Initializing => LocalEngineBadge::Loading(0),
            LocalEngineState::Ready => LocalEngineBadge::Ready(
                status
                    .last_timings
                    .as_ref()
                    .map(|t| t.tokens_per_second)
                    .filter(|v| *v > 0.0),
            ),
            LocalEngineState::Error => {
                LocalEngineBadge::Error(status.last_error.unwrap_or_else(|| "Load failed".into()))
            }
            LocalEngineState::Uninitialized => LocalEngineBadge::Idle,
        }
    }

    /// The thinking picker for the model in force (Android `ServiceSelector` rules, plus
    /// token budgets for the local engine).
    pub fn thinking_menu(&self) -> ThinkingMenu {
        let Some(inst) = self.active_service_instance() else {
            return ThinkingMenu {
                current: ThinkingDepth::Default,
                options: Vec::new(),
                adjustable: false,
                is_local: false,
            };
        };
        let svc = service_by_id(&inst.service_id);
        let stored =
            ThinkingDepth::from_wire(&self.settings.instance_thinking_mode(&inst.instance_id));

        if svc.is_on_device {
            return ThinkingMenu {
                current: stored,
                options: vec![
                    ThinkingDepth::Default,
                    ThinkingDepth::Off,
                    ThinkingDepth::Low,
                    ThinkingDepth::Medium,
                    ThinkingDepth::High,
                    ThinkingDepth::Max,
                ],
                adjustable: true,
                is_local: true,
            };
        }

        let is_pro = self
            .pro_manager
            .managed_base_url_for_instance(&inst)
            .is_some();
        let model_id = self
            .pro_manager
            .managed_prompt_alias(&inst)
            .unwrap_or_else(|| self.settings.instance_effective_model_id(&inst.instance_id));
        let scale = ReasoningEffortScale::for_service_and_model(svc.id, &model_id);
        let adjustable = svc.accepts_reasoning_effort
            || svc.reasoning_request_mode != ReasoningRequestMode::None
            || matches!(
                svc.protocol,
                ApiProtocol::AnthropicMessages | ApiProtocol::GeminiGenerateContent
            )
            || is_pro;

        let mut options = vec![ThinkingDepth::Default, ThinkingDepth::Low];
        if scale.has_distinct_medium() {
            options.push(ThinkingDepth::Medium);
        }
        options.push(ThinkingDepth::High);
        if accepts_thinking_disable_toggle(svc.id, &model_id) || scale.supports_off() {
            options.push(ThinkingDepth::Off);
        }
        let is_ultra = is_pro && model_id == gestu_llm::pro::ULTRA_MANAGED_MODEL_ALIAS;
        let clamp_max = is_pro && !is_ultra;
        if !clamp_max && (scale.max().is_some() || stored == ThinkingDepth::Max) {
            options.push(ThinkingDepth::Max);
        }
        let current = if clamp_max && stored == ThinkingDepth::Max {
            ThinkingDepth::High
        } else if stored == ThinkingDepth::Medium && !scale.has_distinct_medium() {
            ThinkingDepth::High
        } else {
            stored
        };
        ThinkingMenu {
            current,
            options,
            adjustable,
            is_local: false,
        }
    }

    /// Stores the thinking level for the model in force.
    pub fn set_active_thinking(&self, depth: ThinkingDepth) {
        if let Some(inst) = self.active_service_instance() {
            self.settings
                .set_instance_thinking_mode(&inst.instance_id, depth.wire_value());
            let _ = self.ui_tx.send(UiNotification::Refresh);
        }
    }
}

/// Debug-server UI actions (`POST /ui/action`), used to drive the running app end to end.
pub fn debug_ui_action(
    c: &Arc<AppController>,
    action: &str,
    args: &serde_json::Value,
) -> serde_json::Value {
    use crate::ui::composer::ComposerMenu;
    use serde_json::json;
    let arg = |k: &str| {
        args.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let refresh = || {
        let _ = c.ui_tx.send(UiNotification::Refresh);
    };
    match action {
        "open_menu" => {
            let menu = match arg("menu").as_str() {
                "model" => Some(ComposerMenu::Model),
                "header" => Some(ComposerMenu::HeaderModel),
                "thinking" => Some(ComposerMenu::Thinking),
                _ => None,
            };
            c.set_composer_menu(menu);
            refresh();
            json!({ "ok": true })
        }
        "add_model_folder" => {
            c.add_model_folder(Path::new(&arg("path")));
            json!({ "ok": true, "folders": c.model_folders() })
        }
        "remove_model_folder" => {
            c.remove_model_folder(&arg("path"));
            json!({ "ok": true, "folders": c.model_folders() })
        }
        "select_local_model" => {
            let p = PathBuf::from(arg("path"));
            c.select_local_model(&p);
            let detected = LocalModelFormat::detect_from_path(&p).map(|f| f.badge());
            json!({
                "ok": true,
                "selected": c.selected_local_model(),
                "format": detected,
            })
        }
        "select_instance" => {
            c.select_service_instance(&arg("id"));
            json!({ "ok": true })
        }
        "set_thinking" => {
            c.set_active_thinking(ThinkingDepth::from_wire(&arg("level")));
            json!({ "ok": true })
        }
        "set_local_ctx" => {
            let mut next = c.settings.local_engine_launch_config();
            next.ctx_size = arg("tokens").parse().unwrap_or(0);
            c.settings.set_local_engine_launch_config(&next);
            c.reload_local_llama_config();
            json!({ "ok": true, "ctx_size": next.normalized().ctx_size })
        }
        "set_vram_headroom" => {
            let mut next = c.settings.local_engine_launch_config();
            next.vram_headroom_mb = arg("mb").parse().unwrap_or(1536);
            c.settings.set_local_engine_launch_config(&next);
            c.reload_local_llama_config();
            json!({ "ok": true, "vram_headroom_mb": next.normalized().vram_headroom_mb })
        }
        "set_shell_sandbox" => {
            c.settings.set_shell_sandbox_mode(&arg("mode"));
            refresh();
            json!({ "ok": true, "mode": c.settings.shell_sandbox_mode() })
        }
        "set_kv_in_ram" => {
            let mut next = c.settings.local_engine_launch_config();
            next.kv_cache_in_ram = matches!(arg("enabled").as_str(), "true" | "1" | "on");
            c.settings.set_local_engine_launch_config(&next);
            c.reload_local_llama_config();
            json!({ "ok": true, "kv_cache_in_ram": next.kv_cache_in_ram })
        }
        "set_llama_server_exe" => {
            let mut next = c.settings.local_engine_launch_config();
            next.server_exe_path = arg("path");
            c.settings.set_local_engine_launch_config(&next);
            c.reload_local_llama_config();
            json!({ "ok": true, "server_exe_path": next.server_exe_path })
        }
        "set_kv_quant" => {
            let mut next = c.settings.local_engine_launch_config();
            next.kv_cache_quant = arg("quant");
            c.settings.set_local_engine_launch_config(&next);
            c.reload_local_llama_config();
            json!({ "ok": true, "kv_cache_quant": next.normalized().kv_cache_quant })
        }
        "send" => {
            c.send_user_message(arg("text"));
            json!({ "ok": true })
        }
        "attach_file" => {
            let p = PathBuf::from(arg("path"));
            match c.add_attachment_from_path(&p) {
                Ok(()) => json!({ "ok": true, "path": p.display().to_string() }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "open_widget" => {
            // Debug path: assume a dark system theme (only matters for the System theme mode).
            let palette = c.current_palette(true);
            crate::live_widget::open_widget_window(c, &arg("source"), &palette);
            json!({ "ok": true })
        }
        "inline_widget_state" => json!({
            "ok": true,
            "inline": crate::inline_widget::debug_snapshot(),
        }),
        "new_chat" => {
            c.new_conversation();
            refresh();
            json!({ "ok": true })
        }
        "select_chat" => {
            c.select_conversation(&arg("id"));
            refresh();
            json!({ "ok": true })
        }
        "archive_chat" => {
            let archived = args
                .get("archived")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            c.set_conversation_archived(&arg("id"), archived);
            json!({ "ok": true, "archived": archived })
        }
        "stop" => {
            c.stop_streaming();
            json!({ "ok": true })
        }
        "inject_reply" => {
            // Debug: append an assistant reply to the open chat (in memory only), to check how
            // rich content renders without depending on what a model writes.
            let msg = gestu_storage::models::ChatMessage {
                id: uuid::Uuid::new_v4().to_string(),
                role: gestu_storage::models::ChatRole::Assistant,
                parts: vec![gestu_storage::models::MessagePart::Text(arg("text"))],
                attachments: Vec::new(),
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: chrono::Utc::now().timestamp_millis(),
                stat: None,
                created_files: Vec::new(),
            };
            {
                let mut guard = write_recover(&c.chat_messages);
                std::sync::Arc::make_mut(&mut *guard).push(msg);
            }
            refresh();
            json!({ "ok": true })
        }
        "open_services" => {
            *write_recover(&c.active_settings_section) = crate::state::SettingsSection::Services;
            *write_recover(&c.active_route) = crate::state::AppRoute::Settings;
            refresh();
            json!({ "ok": true })
        }
        "open_local_ai" => {
            *write_recover(&c.active_settings_section) = crate::state::SettingsSection::LocalAi;
            *write_recover(&c.active_route) = crate::state::AppRoute::Settings;
            refresh();
            json!({ "ok": true })
        }
        "open_dialog" => {
            let _ = c.ui_tx.send(UiNotification::DebugOpenDialog);
            json!({ "ok": true })
        }
        "voice_toggle" => {
            c.toggle_voice_mode();
            json!({ "ok": true, "voiceMode": c.voice_mode() })
        }
        "voice_say" => {
            // Stands in for a finished utterance from the speech recogniser.
            let taken = c.voice_take_utterance(&arg("text"));
            json!({ "ok": taken })
        }
        "voice_state" => json!({
            "ok": true,
            "voiceMode": c.voice_mode(),
            "phase": format!("{:?}", c.voice_phase()),
            "dictating": c.is_dictating.load(std::sync::atomic::Ordering::SeqCst),
            "streaming": c.is_streaming.load(std::sync::atomic::Ordering::SeqCst),
            "speaking": read_recover(&c.is_speaking_msg_id).is_some(),
            "status": c.stream_status.read_recover().clone(),
            "messages": read_recover(&c.chat_messages).len(),
        }),
        "picker_state" => {
            let (cloud, local) = c.model_choices();
            let row = |m: &ModelChoice| json!({ "title": m.title, "subtitle": m.subtitle, "active": m.active });
            let menu = c.thinking_menu();
            let msgs = read_recover(&c.chat_messages).clone();
            let last = msgs
                .iter()
                .rev()
                .find(|m| m.role == gestu_storage::models::ChatRole::Assistant);
            json!({
                "ok": true,
                "cloud": cloud.iter().map(row).collect::<Vec<_>>(),
                "local": local.iter().map(row).collect::<Vec<_>>(),
                "suggested": c.suggested_model_folders(),
                "folders": c.model_folders(),
                "badge": format!("{:?}", c.local_engine_badge()),
                "thinking": {
                    "current": thinking_label(menu.current),
                    "options": menu.options.iter().map(|d| thinking_label(*d)).collect::<Vec<_>>(),
                    "adjustable": menu.adjustable,
                },
                "streaming": c.is_streaming.load(std::sync::atomic::Ordering::SeqCst),
                "streamReasoningChars": c.stream_reasoning.read_recover().len(),
                "lastAssistant": last.map(|m| json!({
                    "text": m.text(),
                    "stat": m.stat.as_ref().map(|s| format!("{s:?}")),
                })),
            })
        }
        _ => json!({ "ok": false, "error": format!("Unknown action: {action}") }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_display_name_strips_path_and_prefix() {
        assert_eq!(
            local_model_display_name(r"E:\Models\Ternary-Bonsai-2.5-27B-Q2_0.gguf"),
            "Ternary-Bonsai-2.5-27B-Q2_0"
        );
        assert_eq!(
            local_model_display_name(r"E:\Models\Inkling-2-Mini-NVFP4-q8.basalt"),
            "Inkling-2-Mini-NVFP4-q8"
        );
        assert_eq!(
            local_model_display_name(r"E:\Models\Inkling-2-Mini"),
            "Inkling-2-Mini"
        );
        // SafeTensors folders with dots in version numbers must NOT be truncated by file_stem().
        assert_eq!(
            local_model_display_name(r"E:\Models\Qwen2.5-7B-Instruct"),
            "Qwen2.5-7B-Instruct"
        );
        assert_eq!(local_model_display_name("custom-qwen3-4b"), "qwen3-4b");
        assert_eq!(local_model_display_name("  "), "No model selected");
    }

    #[test]
    fn formats_gguf_basalt_and_safetensors_picker_subtitles() {
        let base =
            |format: &str, quant: Option<&str>, size_bytes: u64, vision: bool, path: &str| {
                LocalModelEntry {
                    id: "id".into(),
                    display_name: "Name".into(),
                    file_name: "name".into(),
                    file_path: Some(PathBuf::from(path)),
                    size_bytes,
                    download_url: String::new(),
                    sha256: String::new(),
                    gpu_memory_mb: 1000,
                    default_context_tokens: 8192,
                    max_context_tokens: 32768,
                    kv_per_token_bytes: 50_000,
                    is_recommended: false,
                    is_imported: false,
                    format: format.into(),
                    quantization: quant.map(str::to_string),
                    architecture: None,
                    supports_vision: vision,
                    mmproj_path: None,
                }
            };

        let gguf = base(
            "GGUF",
            Some("Q2_0"),
            8_235_000_000,
            false,
            r"E:\Models\Ternary-Bonsai-2.5-27B-Q2_0.gguf",
        );
        assert_eq!(
            format_local_model_subtitle(&gguf),
            r"GGUF · Q2_0 · 7.7 GB · E:\Models"
        );

        let basalt = base(
            "Basalt",
            Some("NVFP4-Q8"),
            21_184_000_000,
            true,
            r"E:\Models\Inkling-2-Mini-NVFP4-q8.basalt",
        );
        assert_eq!(
            format_local_model_subtitle(&basalt),
            r"BASALT · NVFP4-Q8 · 19.7 GB · vision · E:\Models"
        );

        let hf = base(
            "SafeTensors",
            Some("NVFP4"),
            20_970_000_000,
            true,
            r"E:\Models\Inkling-2-Mini",
        );
        assert_eq!(
            format_local_model_subtitle(&hf),
            r"HF · NVFP4 · 19.5 GB · vision · E:\Models"
        );

        let small_no_quant = base("GGUF", None, 650 * 1_048_576, false, r"E:\Models\tiny.gguf");
        assert_eq!(
            format_local_model_subtitle(&small_no_quant),
            r"GGUF · 650 MB · E:\Models"
        );
    }

    #[test]
    fn counts_all_three_local_model_formats_in_candidate_folder() {
        let root =
            std::env::temp_dir().join(format!("gestu-picker-formats-{}", uuid::Uuid::new_v4()));
        let hf_dir = root.join("Inkling-2-Mini");
        std::fs::create_dir_all(&hf_dir).expect("mkdir");
        std::fs::write(root.join("Bonsai-Q2_0.gguf"), b"gguf").expect("write gguf");
        std::fs::write(root.join("Inkling-2-Mini-NVFP4-q8.basalt"), b"basalt")
            .expect("write basalt");
        std::fs::write(
            hf_dir.join("config.json"),
            r#"{"model_type":"inkling2_loop","architectures":["Inkling2LoopForConditionalGeneration"],"quantization_config":{"quant_algo":"NVFP4"}}"#,
        )
        .expect("write config");
        std::fs::write(hf_dir.join("model-00001-of-00001.safetensors"), b"weights")
            .expect("write safetensors");

        assert_eq!(count_local_models_in_dir(&root), 3);
        assert_eq!(
            LocalModelFormat::detect_from_path(&root.join("Bonsai-Q2_0.gguf")),
            Some(LocalModelFormat::Gguf)
        );
        assert_eq!(
            LocalModelFormat::detect_from_path(&root.join("Inkling-2-Mini-NVFP4-q8.basalt")),
            Some(LocalModelFormat::Basalt)
        );
        assert_eq!(
            LocalModelFormat::detect_from_path(&hf_dir),
            Some(LocalModelFormat::SafeTensors)
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn local_hints_name_the_budget() {
        assert_eq!(
            thinking_hint(ThinkingDepth::Low, true),
            "Think up to 512 tokens"
        );
        assert_eq!(
            thinking_hint(ThinkingDepth::Medium, true),
            "Think up to 2k tokens"
        );
        assert_eq!(
            thinking_hint(ThinkingDepth::High, true),
            "Think up to 8k tokens"
        );
        assert_eq!(
            thinking_hint(ThinkingDepth::Off, true),
            "Answer directly, no thinking"
        );
    }

    #[test]
    fn meta_muse_and_deepseek_reasoning_scales_expose_expected_picker_tiers() {
        // Muse Ember 1.1 / Spark Open / Wonder expose distinct Medium + Max, never Off.
        for (svc, model) in [
            ("meta", "muse-ember-1.1"),
            ("openrouter", "meta/muse-ember-1.1"),
            ("fireworksai", "accounts/fireworks/models/muse-spark-open"),
            ("meta", "muse-wonder-1.0"),
        ] {
            let scale = ReasoningEffortScale::for_service_and_model(svc, model);
            assert!(scale.has_distinct_medium(), "{svc}/{model}");
            assert_eq!(scale.max(), Some("max"), "{svc}/{model}");
            assert!(!scale.supports_off(), "{svc}/{model}");
            assert!(!accepts_thinking_disable_toggle(svc, model), "{svc}/{model}");
        }

        // Muse Glimmer 1.5 exposes distinct Medium, Off, and Max (xhigh).
        let glimmer = ReasoningEffortScale::for_service_and_model(
            "openrouter",
            "meta/muse-glimmer-1.5",
        );
        assert!(glimmer.has_distinct_medium());
        assert!(glimmer.supports_off());
        assert_eq!(glimmer.max(), Some("xhigh"));

        // DeepSeek-V4 exposes Low, High, Off, Max (Medium folded onto High) + vision capability.
        let ds = ReasoningEffortScale::for_service_and_model("deepseek", "deepseek-v4");
        assert!(!ds.has_distinct_medium());
        assert_eq!(ds.max(), Some("max"));
        assert!(accepts_thinking_disable_toggle("deepseek", "deepseek-v4"));
        assert!(gestu_llm::catalog::model_supports_images("deepseek-v4"));
        assert!(gestu_llm::catalog::model_supports_images(
            "accounts/fireworks/models/deepseek-v4p1-flash-1017"
        ));
    }
}
