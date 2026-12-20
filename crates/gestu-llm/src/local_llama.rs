use std::collections::{BTreeMap, HashSet, VecDeque};
use std::net::TcpListener as StdTcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures::StreamExt;
use gestu_storage::models::{ChatMessage, ChatRole, ToolCallRecord};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::adapters::StreamRequest;
use crate::local_engines::{
    BasaltLaunchConfig, LocalBasaltEngine, LocalSafeTensorsEngine, SafeTensorsLaunchConfig,
};
use crate::local_models::{
    LocalModelFormat, discover_unified_local_model_entries_in, resolve_local_model_in,
};
use crate::messages::{
    MAX_REQUEST_MESSAGE_CHARS, OpenAIMessage, cap_for_request, sanitize_tool_messages,
    split_attachments, to_openai_message, unconsumable_note, with_current_time,
};
use crate::runtime_memory::{self, MemoryEvents, Monitor};
use crate::sse::SseDecoder;
use crate::stream::{
    LlmError, StreamAccumulator, StreamEvent, StreamingChatResponse, ThinkingDepth, TokenUsage,
    ToolSchema,
};
use crate::{lock_recover, read_recover, write_recover};

mod voice_device;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const LOOPBACK_HOST: &str = "127.0.0.1";
pub const LAN_BIND_HOST: &str = "0.0.0.0";
pub const DEFAULT_SERVER_PORT: u16 = 8089;
pub const PORT_SCAN_RANGE: u16 = 200;
pub const DEFAULT_REUSE_PORTS: &[u16] = &[8080, 8089];

pub const DEFAULT_GPU_LAYERS: i32 = 99;
pub const MAX_GPU_LAYERS: i32 = 999;
pub const MAX_THREADS: u32 = 256;

pub const MIN_CONTEXT_TOKENS: u32 = 1_024;
pub const DEFAULT_CONTEXT_TOKENS: u32 = 32_768;
pub const MAX_CONTEXT_TOKENS: u32 = 131_072;
pub const CONTEXT_PRESETS: &[(i32, &str)] = &[
    (0, "Auto"),
    (2048, "2k"),
    (4096, "4k"),
    (8192, "8k"),
    (16384, "16k"),
    (24576, "24k"),
    (32768, "32k"),
    (49152, "49k"),
    (65536, "65k"),
    (131072, "128k"),
];
pub const RECOMMENDED_MAX_CONTEXT_TOKENS: u32 = 49_152;
pub const RECOMMENDED_CONTEXT_ALIGNMENT_TOKENS: u32 = 4_096;

pub const DEFAULT_VRAM_HEADROOM_MB: u32 = 1_536;
pub const SAFE_MODE_VRAM_HEADROOM_MB: u32 = 2_048;
pub const MAX_VRAM_HEADROOM_MB: u32 = 16_384;

/// Strips the Windows verbatim UNC prefix (`\\?\`) produced by `std::fs::canonicalize`
/// so external C++/Python inference servers (`llama-server`, `basalt`, `mistralrs-server`)
/// receive standard drive paths (`E:\Models\...`).
pub fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

pub const DEFAULT_CACHE_REUSE_TOKENS: u32 = 256;
pub const MAX_CACHE_REUSE_TOKENS: u32 = 8_192;
pub const DEFAULT_RAM_CACHE_MB: u32 = 8_192;
pub const MAX_RAM_CACHE_MB: u32 = 65_536;
pub const MAX_OUTPUT_TOKENS: u32 = 131_072;

pub const DEFAULT_IDLE_UNLOAD_MINUTES: u32 = 15;
pub const LOG_BUFFER_LINES: usize = 400;

pub const IMPORTS_DIR_NAME: &str = "imports";
pub const CUSTOM_MODEL_ID_PREFIX: &str = "custom-";
pub const SOURCE_DIR_SIDECAR_SUFFIX: &str = ".source";
pub const MIN_MODEL_FILE_BYTES: u64 = 1_000_000;
pub const LOCAL_IMAGE_TOKENS: u64 = 1_100;
pub const MAX_IMAGE_MESSAGES: usize = 2;

pub const KEY_LOCAL_ENGINE_LAUNCH_CONFIG: &str = "gestu_local_engine_launch_config_v1";

const DEFAULT_HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(200);
const DEFAULT_HEALTH_TIMEOUT: Duration = Duration::from_secs(600);
const DEFAULT_EXTERNAL_ATTACH_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_millis(1_500);
const DEFAULT_SHUTDOWN_WAIT: Duration = Duration::from_secs(3);

/// Optional callback invoked with the OS PID immediately after `llama-server` spawns.
/// Used on Windows to assign the child to `WindowsJobObject` so it never outlives Gestu.
pub type ChildPidCallback = Arc<dyn Fn(u32) + Send + Sync>;

#[derive(Debug, Error)]
pub enum LocalLlamaError {
    #[error("This local model is paused. Load it in Settings → Local AI to switch models.")]
    Paused,

    #[error(
        "llama-server executable not found. Choose llama-server.exe in Settings under Local AI or repair the installation."
    )]
    ExecutableNotFound,

    #[error("No local GGUF model found for '{0}'")]
    ModelNotFound(String),

    #[error("Invalid model import: {0}")]
    InvalidImport(String),

    #[error("llama-server failed to start: {0}")]
    ServerStartFailed(String),

    #[error("{0}")]
    MemoryPressure(String),

    #[error("The local model server stopped unexpectedly: {0}")]
    ServerStopped(String),

    #[error("llama-server HTTP {status}: {body}")]
    Http { status: u16, body: String },

    #[error("Cancelled")]
    Cancelled,

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl LocalLlamaError {
    /// True when the server refused a request due to context window overflow.
    pub fn is_context_overflow(&self) -> bool {
        match self {
            Self::Http { body, .. } => {
                let lower = body.to_ascii_lowercase();
                lower.contains("exceed") || lower.contains("context")
            }
            _ => false,
        }
    }
}

impl From<LocalLlamaError> for LlmError {
    fn from(err: LocalLlamaError) -> Self {
        match err {
            LocalLlamaError::Cancelled => LlmError::Cancelled,
            LocalLlamaError::MemoryPressure(msg) => LlmError::MemoryPressure(msg),
            LocalLlamaError::Http { status, body } => LlmError::from_status(status, body),
            LocalLlamaError::ServerStopped(msg) => LlmError::Connection(msg),
            other => LlmError::Generic(other.to_string()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum KvCacheQuant {
    F16,
    #[default]
    Q8_0,
    Q4_0,
}

impl KvCacheQuant {
    pub fn as_flag_value(&self) -> &'static str {
        match self {
            Self::F16 => "f16",
            Self::Q8_0 => "q8_0",
            Self::Q4_0 => "q4_0",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "off" | "none" | "f16" => Self::F16,
            "q4_0" => Self::Q4_0,
            _ => Self::Q8_0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "UPPERCASE")]
pub enum HardwareBackend {
    #[default]
    Auto,
    Gpu,
    Cpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "UPPERCASE")]
pub enum LocalEngineState {
    #[default]
    Uninitialized,
    Initializing,
    Ready,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LocalEngineLogSource {
    LlamaServer,
    Lifecycle,
    Compaction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalEngineLogLine {
    pub timestamp_epoch_ms: i64,
    pub source: LocalEngineLogSource,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalGenerationTimings {
    pub prompt_tokens: u64,
    pub cache_tokens: u64,
    pub generated_tokens: u64,
    #[serde(default)]
    pub predicted_ms: f64,
    pub tokens_per_second: f64,
    pub prompt_tokens_per_second: f64,
    pub context_tokens_used: u64,
    pub context_window_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalEngineStatusSnapshot {
    pub state: LocalEngineState,
    pub active_model_id: Option<String>,
    pub active_model_path: Option<PathBuf>,
    pub active_server_url: Option<String>,
    pub active_backend: Option<HardwareBackend>,
    pub is_managed_process: bool,
    pub vision_enabled: bool,
    pub context_window_tokens: u32,
    pub last_timings: Option<LocalGenerationTimings>,
    pub last_launch_args_redacted: Vec<String>,
    pub last_error: Option<String>,
    #[serde(default)]
    pub memory_status: Option<String>,
}

/// Curated or imported local model descriptor matching Kotlin `LocalModel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalModelEntry {
    pub id: String,
    pub display_name: String,
    pub file_name: String,
    pub file_path: Option<PathBuf>,
    pub size_bytes: u64,
    pub download_url: String,
    pub sha256: String,
    pub gpu_memory_mb: u32,
    pub default_context_tokens: u32,
    pub max_context_tokens: u32,
    pub kv_per_token_bytes: u32,
    pub is_recommended: bool,
    pub is_imported: bool,
    pub format: String,
    pub quantization: Option<String>,
    pub architecture: Option<String>,
    pub supports_vision: bool,
    pub mmproj_path: Option<PathBuf>,
}

impl LocalModelEntry {
    /// Returns the typed [`LocalModelFormat`] for this model entry (defaults to GGUF).
    pub fn model_format(&self) -> LocalModelFormat {
        LocalModelFormat::from_str_lossy(&self.format)
    }
}

/// A local `.gguf` file discovered on disk and ready to launch with `llama-server`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadedLocalModel {
    pub id: String,
    pub display_name: String,
    pub file_name: String,
    pub file_path: PathBuf,
    pub size_bytes: u64,
    pub quantization: Option<String>,
    pub mmproj_path: Option<PathBuf>,
}

/// Returns the default Windows local model storage directory (`%LOCALAPPDATA%\Gestu Data\models`).
pub fn default_models_dir() -> PathBuf {
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA")
        && !local_app_data.trim().is_empty()
    {
        return PathBuf::from(local_app_data)
            .join("Gestu Data")
            .join("models");
    }
    if let Ok(profile) = std::env::var("USERPROFILE")
        && !profile.trim().is_empty()
    {
        return PathBuf::from(profile)
            .join("AppData")
            .join("Local")
            .join("Gestu Data")
            .join("models");
    }
    std::env::temp_dir().join("Gestu Data").join("models")
}

/// Verified model catalog entries (pinned commits & digests matching `LocalModelCatalog.kt`),
/// alongside guidance for user-imported `.gguf` models.
pub fn catalog_models() -> Vec<LocalModelEntry> {
    vec![
        LocalModelEntry {
            id: "gemma-4-e2b-it".into(),
            display_name: "Gemma 4 E2B IT".into(),
            file_name: "gemma-4-E2B-it.litertlm".into(),
            file_path: None,
            size_bytes: 2_588_147_712,
            download_url: "https://huggingface.co/litert-community/gemma-4-E2B-it-litert-lm/resolve/9262660a1676eed6d0c477ab1a86344430854664/gemma-4-E2B-it.litertlm".into(),
            sha256: "181938105e0eefd105961417e8da75903eacda102c4fce9ce90f50b97139a63c".into(),
            gpu_memory_mb: 676,
            default_context_tokens: 4_096,
            max_context_tokens: 32_768,
            kv_per_token_bytes: 50_000,
            is_recommended: true,
            is_imported: false,
            format: "LiteRT".into(),
            quantization: None,
            architecture: Some("gemma4".into()),
            supports_vision: true,
            mmproj_path: None,
        },
        LocalModelEntry {
            id: "gemma-4-e4b-it".into(),
            display_name: "Gemma 4 E4B IT".into(),
            file_name: "gemma-4-E4B-it.litertlm".into(),
            file_path: None,
            size_bytes: 3_659_530_240,
            download_url: "https://huggingface.co/litert-community/gemma-4-E4B-it-litert-lm/resolve/f7ad3343bd6ebc9607f4dc3bc4f2398bd5749bc5/gemma-4-E4B-it.litertlm".into(),
            sha256: "0b2a8980ce155fd97673d8e820b4d29d9c7d99b8fa6806f425d969b145bd52e0".into(),
            gpu_memory_mb: 710,
            default_context_tokens: 4_096,
            max_context_tokens: 32_768,
            kv_per_token_bytes: 75_000,
            is_recommended: false,
            is_imported: false,
            format: "LiteRT".into(),
            quantization: None,
            architecture: Some("gemma4".into()),
            supports_vision: true,
            mmproj_path: None,
        },
        LocalModelEntry {
            id: "qwen3-0.6b".into(),
            display_name: "Qwen3 0.6B".into(),
            file_name: "Qwen3-0.6B.litertlm".into(),
            file_path: None,
            size_bytes: 614_236_160,
            download_url: "https://huggingface.co/litert-community/Qwen3-0.6B/resolve/dd97997951bb15a2a71f539ba17f604707c0b11a/Qwen3-0.6B.litertlm".into(),
            sha256: "555579ff2f4fd13379abe69c1c3ab5200f7338bc92471557f1d6614a6e5ab0b4".into(),
            gpu_memory_mb: 300,
            default_context_tokens: 4_096,
            max_context_tokens: 32_768,
            kv_per_token_bytes: 35_000,
            is_recommended: false,
            is_imported: false,
            format: "LiteRT".into(),
            quantization: None,
            architecture: Some("qwen3".into()),
            supports_vision: false,
            mmproj_path: None,
        },
    ]
}

/// True when `file_name` ends with `.gguf` (case-insensitive) and has a stem before the dot.
pub fn is_gguf_extension(file_name: &str) -> bool {
    let base = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    let Some((stem, ext)) = base.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && ext.eq_ignore_ascii_case("gguf")
}

/// True when `file_name` looks like a vision projector (`mmproj*.gguf`) rather than a chat model.
pub fn is_mmproj_filename(file_name: &str) -> bool {
    let lower = file_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(file_name)
        .to_ascii_lowercase();
    is_gguf_extension(&lower) && lower.contains("mmproj")
}

/// Extracts a GGUF quantization tag (e.g. `Q4_K_M`, `Q8_0`, `IQ4_XS`, `BF16`, `F16`) from a filename.
pub fn extract_quant_from_filename(file_name: &str) -> Option<String> {
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    for token in stem.split(['-', '.', ' ']) {
        let up = token.to_ascii_uppercase();
        if matches!(up.as_str(), "F16" | "BF16" | "F32") {
            return Some(up);
        }
        let is_q = (up.starts_with('Q')
            && up.len() >= 4
            && up.as_bytes()[1].is_ascii_digit()
            && up.as_bytes()[2] == b'_')
            || (up.starts_with("IQ")
                && up.len() >= 5
                && up.as_bytes()[2].is_ascii_digit()
                && up.as_bytes()[3] == b'_');
        if is_q && up.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Some(up);
        }
    }
    None
}

/// Sanitizes an imported model filename for safe storage under `imports/`, preventing traversal.
pub fn sanitize_import_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("").trim();
    if base.is_empty() || base == "." || base == ".." {
        return "model.gguf".to_string();
    }
    let sanitized: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches(['_', '.']);
    if trimmed.is_empty() {
        "model.gguf".to_string()
    } else if !is_gguf_extension(trimmed) {
        format!("{trimmed}.gguf")
    } else {
        trimmed.to_string()
    }
}

/// Reads the `.source` sidecar written alongside an imported model (recording its original directory).
pub fn read_source_package_dir(model_file: &Path) -> Option<PathBuf> {
    let parent = model_file.parent()?;
    let name = model_file.file_name()?.to_str()?;
    let sidecar = parent.join(format!("{name}{SOURCE_DIR_SIDECAR_SUFFIX}"));
    let raw = std::fs::read_to_string(sidecar).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let dir = PathBuf::from(trimmed);
    dir.is_dir().then_some(dir)
}

/// Finds a sibling `mmproj*.gguf` vision projector next to `model_file` or in its `.source` package.
pub fn find_mmproj_file(model_file: &Path) -> Option<PathBuf> {
    let model_name_lower = model_file
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut candidate_dirs = Vec::new();
    if let Some(p) = model_file.parent() {
        candidate_dirs.push(p.to_path_buf());
    }
    if let Some(src) = read_source_package_dir(model_file) {
        if let Some(src_parent) = src.parent() {
            candidate_dirs.push(src.clone());
            candidate_dirs.push(src_parent.to_path_buf());
        } else {
            candidate_dirs.push(src);
        }
    }

    let mut seen = HashSet::new();
    for dir in candidate_dirs {
        if !seen.insert(dir.clone()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut matches: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                        is_mmproj_filename(n) && n.to_ascii_lowercase() != model_name_lower
                    })
            })
            .collect();
        matches.sort();
        if let Some(found) = matches.into_iter().next() {
            return Some(found);
        }
    }
    None
}

/// How deep a user-added model folder is searched (the folder itself is depth 0).
pub const MODEL_FOLDER_SCAN_DEPTH: usize = 3;

/// Collects `dir` and its subfolders down to `depth` levels, skipping hidden folders and
/// Hugging Face cache folders so a large library stays quick to scan.
fn collect_scan_dirs(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if !dir.is_dir() {
        return;
    }
    out.push(dir.to_path_buf());
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.starts_with('.') || name.eq_ignore_ascii_case("$RECYCLE.BIN") {
            continue;
        }
        if path.is_dir() {
            collect_scan_dirs(&path, depth - 1, out);
        }
    }
}

/// Discovers local `.gguf` models inside `models_dir`, `models_dir/imports/`, and immediate
/// subdirectories (`models_dir/<id>/*.gguf`). Skips `mmproj*.gguf` projectors and `.tmp` files.
pub fn discover_gguf_models(models_dir: &Path) -> Vec<DownloadedLocalModel> {
    discover_gguf_models_in(models_dir, &[])
}

/// Discovers `.gguf` models in the managed `models_dir` plus each user-added model folder.
///
/// User folders are read in place (nothing is copied) and searched
/// [`MODEL_FOLDER_SCAN_DEPTH`] levels deep, so a library such as `E:\Models\<family>\*.gguf`
/// is found without importing multi-gigabyte files into the app data folder.
pub fn discover_gguf_models_in(
    models_dir: &Path,
    extra_dirs: &[PathBuf],
) -> Vec<DownloadedLocalModel> {
    let mut dirs_to_scan = Vec::new();
    if models_dir.is_dir() {
        collect_scan_dirs(models_dir, 2, &mut dirs_to_scan);
    }
    for extra in extra_dirs {
        collect_scan_dirs(extra, MODEL_FOLDER_SCAN_DEPTH, &mut dirs_to_scan);
    }
    if dirs_to_scan.is_empty() {
        return Vec::new();
    }

    let mut seen_paths = HashSet::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut found = Vec::new();

    for dir in dirs_to_scan {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if file_name.starts_with('.')
                || !is_gguf_extension(file_name)
                || is_mmproj_filename(file_name)
            {
                continue;
            }
            let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !seen_paths.insert(canonical) {
                continue;
            }
            let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(file_name);
            // Two folders may hold files with the same name; the later one gets a suffix
            // so every listed model can be told apart and selected.
            let mut id = format!("{CUSTOM_MODEL_ID_PREFIX}{stem}");
            let mut n = 2;
            while !seen_ids.insert(id.to_ascii_lowercase()) {
                id = format!("{CUSTOM_MODEL_ID_PREFIX}{stem}-{n}");
                n += 1;
            }
            let quantization = extract_quant_from_filename(file_name);
            let mmproj_path = find_mmproj_file(&path);
            found.push(DownloadedLocalModel {
                id,
                display_name: stem.to_string(),
                file_name: file_name.to_string(),
                file_path: path,
                size_bytes,
                quantization,
                mmproj_path,
            });
        }
    }

    found.sort_by(|a, b| {
        a.file_name
            .to_ascii_lowercase()
            .cmp(&b.file_name.to_ascii_lowercase())
    });
    found
}

/// Returns `DownloadedLocalModel` entries converted into `LocalModelEntry` metadata for settings UI.
pub fn discover_local_model_entries(models_dir: &Path) -> Vec<LocalModelEntry> {
    discover_local_model_entries_in(models_dir, &[])
}

/// [`discover_local_model_entries`] across the managed folder and user-added model folders,
/// discovering GGUF, Basalt (`.basalt`), and HuggingFace SafeTensors directories in place.
pub fn discover_local_model_entries_in(
    models_dir: &Path,
    extra_dirs: &[PathBuf],
) -> Vec<LocalModelEntry> {
    discover_unified_local_model_entries_in(models_dir, extra_dirs)
}

/// Imports a user-supplied `.gguf` file into `models_dir/imports/` using atomic copy + rename,
/// avoiding filename collisions and writing a `.source` sidecar for companion `mmproj`/`llama-server`.
pub fn import_gguf_model(
    source_path: &Path,
    models_dir: &Path,
) -> Result<DownloadedLocalModel, LocalLlamaError> {
    import_gguf_model_with_min_bytes(source_path, models_dir, MIN_MODEL_FILE_BYTES)
}

/// Like [`import_gguf_model`] with a configurable minimum byte size (useful for unit tests).
pub fn import_gguf_model_with_min_bytes(
    source_path: &Path,
    models_dir: &Path,
    min_bytes: u64,
) -> Result<DownloadedLocalModel, LocalLlamaError> {
    if !source_path.is_file() {
        return Err(LocalLlamaError::InvalidImport(format!(
            "Source file does not exist: {}",
            source_path.display()
        )));
    }
    let raw_name = source_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| LocalLlamaError::InvalidImport("Invalid UTF-8 file name".into()))?;
    if !is_gguf_extension(raw_name) {
        return Err(LocalLlamaError::InvalidImport(
            "Only .gguf model files can be imported for llama-server".into(),
        ));
    }
    if is_mmproj_filename(raw_name) {
        return Err(LocalLlamaError::InvalidImport(
            "Vision projector (mmproj) files are paired automatically; import the main model .gguf instead".into(),
        ));
    }
    let src_len = std::fs::metadata(source_path)?.len();
    if src_len < min_bytes {
        return Err(LocalLlamaError::InvalidImport(format!(
            "Model file is too small ({src_len} bytes; minimum {min_bytes} bytes)"
        )));
    }

    let imports_dir = models_dir.join(IMPORTS_DIR_NAME);
    std::fs::create_dir_all(&imports_dir)?;

    let sanitized = sanitize_import_filename(raw_name);
    let existing_lower: HashSet<String> = std::fs::read_dir(&imports_dir)?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let (base_no_ext, ext) = sanitized
        .rsplit_once('.')
        .unwrap_or((sanitized.as_str(), "gguf"));
    let mut candidate = sanitized.clone();
    let mut counter = 2u32;
    while existing_lower.contains(&candidate.to_ascii_lowercase()) {
        candidate = format!("{base_no_ext}_{counter}.{ext}");
        counter += 1;
    }

    let dest_path = imports_dir.join(&candidate);
    let tmp_path = imports_dir.join(format!(".{candidate}.{}.tmp", Uuid::new_v4().simple()));
    if let Err(err) = std::fs::copy(source_path, &tmp_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(LocalLlamaError::Io(err));
    }
    if let Err(err) = std::fs::rename(&tmp_path, &dest_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(LocalLlamaError::Io(err));
    }

    if let Some(src_parent) = source_path.parent()
        && let Some(src_dir_str) = src_parent.to_str()
    {
        let sidecar = imports_dir.join(format!("{candidate}{SOURCE_DIR_SIDECAR_SUFFIX}"));
        let _ = std::fs::write(sidecar, src_dir_str);
    }

    let stem = dest_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&candidate);
    let mmproj_path = find_mmproj_file(&dest_path);

    Ok(DownloadedLocalModel {
        id: format!("{CUSTOM_MODEL_ID_PREFIX}{stem}"),
        display_name: stem.to_string(),
        file_name: candidate,
        file_path: dest_path,
        size_bytes: src_len,
        quantization: extract_quant_from_filename(raw_name),
        mmproj_path,
    })
}

/// Deletes a discovered local model (plus its `.source` / `.sha256` sidecars) by id or filename.
/// Returns `Ok(true)` if a matching model was deleted, `Ok(false)` if none matched.
pub fn delete_local_model(
    models_dir: &Path,
    model_id_or_name: &str,
) -> Result<bool, LocalLlamaError> {
    let needle = model_id_or_name.trim();
    if needle.is_empty() {
        return Ok(false);
    }
    let models = discover_gguf_models(models_dir);
    let Some(target) = models.into_iter().find(|m| {
        m.id.eq_ignore_ascii_case(needle)
            || m.file_name.eq_ignore_ascii_case(needle)
            || m.display_name.eq_ignore_ascii_case(needle)
    }) else {
        return Ok(false);
    };

    // Guard against deleting anything outside models_dir.
    let canonical_root =
        std::fs::canonicalize(models_dir).unwrap_or_else(|_| models_dir.to_path_buf());
    let canonical_target =
        std::fs::canonicalize(&target.file_path).unwrap_or_else(|_| target.file_path.clone());
    if !canonical_target.starts_with(&canonical_root) {
        return Err(LocalLlamaError::InvalidImport(
            "Refusing to delete file outside models directory".into(),
        ));
    }

    std::fs::remove_file(&target.file_path)?;
    if let Some(parent) = target.file_path.parent() {
        let source_sidecar =
            parent.join(format!("{}{SOURCE_DIR_SIDECAR_SUFFIX}", target.file_name));
        let sha_sidecar = parent.join(format!("{}.sha256", target.file_name));
        let _ = std::fs::remove_file(source_sidecar);
        let _ = std::fs::remove_file(sha_sidecar);
    }
    Ok(true)
}

/// Resolves a model identifier, filename, or direct `.gguf` path to an on-disk `.gguf` file.
pub fn resolve_model_path(models_dir: &Path, model_id_or_path: &str) -> Option<PathBuf> {
    resolve_model_path_in(models_dir, &[], model_id_or_path)
}

/// [`resolve_model_path`] that also searches user-added model folders.
pub fn resolve_model_path_in(
    models_dir: &Path,
    extra_dirs: &[PathBuf],
    model_id_or_path: &str,
) -> Option<PathBuf> {
    let trimmed = model_id_or_path.trim();
    if !trimmed.is_empty() {
        let direct = PathBuf::from(trimmed);
        if direct.is_file() && is_gguf_extension(trimmed) {
            return Some(direct);
        }
    }

    let discovered = discover_gguf_models_in(models_dir, extra_dirs);
    if trimmed.is_empty() {
        return discovered.into_iter().next().map(|m| m.file_path);
    }
    discovered
        .into_iter()
        .find(|m| {
            m.id.eq_ignore_ascii_case(trimmed)
                || m.file_name.eq_ignore_ascii_case(trimmed)
                || m.display_name.eq_ignore_ascii_case(trimmed)
        })
        .map(|m| m.file_path)
}

/// Launch configuration for the managed `llama-server` GGUF process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlamaLaunchConfig {
    #[serde(default = "default_context_tokens")]
    pub context_tokens: u32,
    /// When true (`ctx_size == 0` / "Auto"), GGUF launches automatically size context for the
    /// detected RAM/VRAM budget instead of always using `DEFAULT_CONTEXT_TOKENS`.
    #[serde(default)]
    pub auto_context: bool,
    #[serde(default = "default_gpu_layers")]
    pub gpu_layers: i32,
    #[serde(default = "default_true")]
    pub cpu_fallback: bool,
    #[serde(default)]
    pub threads: u32,
    #[serde(default)]
    pub max_output_tokens: u32,
    #[serde(default = "default_true")]
    pub flash_attention: bool,
    #[serde(default)]
    pub kv_cache_quant: KvCacheQuant,
    /// When true, passes `-nkvo` (`--no-kv-offload`) so model weights stay on GPU while large
    /// context KV caches (64k–128k) allocate in system RAM.
    #[serde(default)]
    pub kv_cache_in_ram: bool,
    /// MoE expert CPU offload: 0 = Auto, -1 = All experts in RAM (`-cmoe`),
    /// N > 0 = First N MoE layers in RAM (`-ncmoe N`) while keeping attention/KV/hot experts on GPU.
    #[serde(default)]
    pub moe_cpu_layers: i32,
    /// System RAM prompt-cache size passed via `--cache-ram <MiB>` (0 disables RAM prompt cache).
    #[serde(default = "default_ram_cache_mb")]
    pub ram_cache_mb: u32,
    #[serde(default = "default_cache_reuse_tokens")]
    pub cache_reuse_tokens: u32,
    #[serde(default = "default_vram_headroom_mb")]
    pub vram_headroom_mb: u32,
    #[serde(default)]
    pub vision_projector_enabled: bool,
    #[serde(default = "default_idle_unload_minutes")]
    pub idle_unload_minutes: u32,
    #[serde(default)]
    pub server_executable_path: String,
    #[serde(default)]
    pub external_server_url: String,
    /// Optional Bearer API key sent when attaching to an external / LAN Hub `llama-server`.
    #[serde(default)]
    pub external_server_api_key: String,
    /// When true, binds the managed `llama-server` to `0.0.0.0` (with Bearer auth enforced)
    /// so thin office PCs on the same LAN can share this workstation's local model.
    #[serde(default)]
    pub share_on_lan: bool,
    /// Persistent Bearer token enforced when `share_on_lan` is enabled.
    #[serde(default)]
    pub lan_api_key: String,
    #[serde(default)]
    pub models_dir: Option<PathBuf>,
    /// User-added folders searched for `.gguf` files in place (e.g. `E:\Models`).
    #[serde(default)]
    pub extra_model_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub extra_args: Vec<String>,
    #[serde(default = "default_true")]
    pub reuse_existing_server: bool,
}

fn default_context_tokens() -> u32 {
    DEFAULT_CONTEXT_TOKENS
}
fn default_gpu_layers() -> i32 {
    DEFAULT_GPU_LAYERS
}
fn default_cache_reuse_tokens() -> u32 {
    DEFAULT_CACHE_REUSE_TOKENS
}
fn default_ram_cache_mb() -> u32 {
    DEFAULT_RAM_CACHE_MB
}
fn default_vram_headroom_mb() -> u32 {
    DEFAULT_VRAM_HEADROOM_MB
}
fn default_idle_unload_minutes() -> u32 {
    DEFAULT_IDLE_UNLOAD_MINUTES
}
fn default_true() -> bool {
    true
}

impl Default for LlamaLaunchConfig {
    fn default() -> Self {
        Self {
            context_tokens: DEFAULT_CONTEXT_TOKENS,
            auto_context: false,
            gpu_layers: DEFAULT_GPU_LAYERS,
            cpu_fallback: true,
            threads: 0,
            max_output_tokens: 0,
            flash_attention: true,
            kv_cache_quant: KvCacheQuant::Q8_0,
            kv_cache_in_ram: false,
            moe_cpu_layers: 0,
            ram_cache_mb: DEFAULT_RAM_CACHE_MB,
            cache_reuse_tokens: DEFAULT_CACHE_REUSE_TOKENS,
            vram_headroom_mb: DEFAULT_VRAM_HEADROOM_MB,
            vision_projector_enabled: false,
            idle_unload_minutes: DEFAULT_IDLE_UNLOAD_MINUTES,
            server_executable_path: String::new(),
            external_server_url: String::new(),
            external_server_api_key: String::new(),
            share_on_lan: false,
            lan_api_key: String::new(),
            models_dir: None,
            extra_model_dirs: Vec::new(),
            extra_args: Vec::new(),
            reuse_existing_server: true,
        }
    }
}

impl LlamaLaunchConfig {
    /// Returns a clamped, sanitized copy suitable for launching `llama-server`.
    pub fn normalized(&self) -> Self {
        let auto_context = self.auto_context || self.context_tokens == 0;
        let context_tokens = if self.context_tokens == 0 {
            DEFAULT_CONTEXT_TOKENS
        } else {
            self.context_tokens
                .clamp(MIN_CONTEXT_TOKENS, MAX_CONTEXT_TOKENS)
        };
        let gpu_layers = if self.gpu_layers < 0 {
            DEFAULT_GPU_LAYERS
        } else {
            self.gpu_layers.min(MAX_GPU_LAYERS)
        };
        Self {
            context_tokens,
            auto_context,
            gpu_layers,
            cpu_fallback: self.cpu_fallback,
            threads: self.threads.min(MAX_THREADS),
            max_output_tokens: self.max_output_tokens.min(MAX_OUTPUT_TOKENS),
            flash_attention: self.flash_attention,
            kv_cache_quant: self.kv_cache_quant,
            kv_cache_in_ram: self.kv_cache_in_ram,
            moe_cpu_layers: self.moe_cpu_layers.clamp(-1, 256),
            ram_cache_mb: self.ram_cache_mb.min(MAX_RAM_CACHE_MB),
            cache_reuse_tokens: self.cache_reuse_tokens.min(MAX_CACHE_REUSE_TOKENS),
            vram_headroom_mb: self.vram_headroom_mb.min(MAX_VRAM_HEADROOM_MB),
            vision_projector_enabled: self.vision_projector_enabled,
            idle_unload_minutes: self.idle_unload_minutes,
            server_executable_path: self.server_executable_path.trim().to_string(),
            external_server_url: self
                .external_server_url
                .trim()
                .trim_end_matches('/')
                .to_string(),
            external_server_api_key: self.external_server_api_key.trim().to_string(),
            share_on_lan: self.share_on_lan,
            lan_api_key: self.lan_api_key.trim().to_string(),
            models_dir: self.models_dir.clone(),
            extra_model_dirs: self.extra_model_dirs.clone(),
            extra_args: self
                .extra_args
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            reuse_existing_server: self.reuse_existing_server,
        }
    }

    pub fn effective_models_dir(&self) -> PathBuf {
        self.models_dir.clone().unwrap_or_else(default_models_dir)
    }

    pub fn preferred_backend(&self) -> HardwareBackend {
        if self.gpu_layers == 0 {
            HardwareBackend::Cpu
        } else {
            HardwareBackend::Gpu
        }
    }

    /// Constructs the CLI arguments for `llama-server` (excluding argv[0]), matching
    /// `GgufLlamaServerRunner.buildLaunchArgs`.
    pub fn build_launch_args(
        &self,
        model_file: &Path,
        mmproj_file: Option<&Path>,
        port: u16,
        gpu_layers: i32,
        api_key: Option<&str>,
        include_optional_optimizations: bool,
    ) -> Vec<String> {
        let cfg = self.normalized();
        let extra_lower: Vec<String> = cfg
            .extra_args
            .iter()
            .map(|a| a.to_ascii_lowercase())
            .collect();
        let has_extra_flag = |flags: &[&str]| -> bool {
            flags.iter().any(|flag| {
                let prefix = format!("{flag}=");
                extra_lower
                    .iter()
                    .any(|arg| arg == flag || arg.starts_with(&prefix))
            })
        };

        let mut args = Vec::with_capacity(32);
        args.push("-m".into());
        args.push(model_file.to_string_lossy().into_owned());
        args.push("--host".into());
        args.push(if cfg.share_on_lan {
            LAN_BIND_HOST.into()
        } else {
            LOOPBACK_HOST.into()
        });
        args.push("--port".into());
        args.push(port.to_string());
        args.push("-c".into());
        args.push(cfg.context_tokens.to_string());

        // When `kv_cache_in_ram` (`-nkvo`) or explicit MoE CPU offload (`-cmoe` / `-ncmoe`) is
        // enabled, use explicit `-ngl` instead of `-fit on` so llama-server honors the requested
        // GPU/RAM split cleanly without `-fit` shrinking context or overriding MoE placement.
        let fit_with_headroom = include_optional_optimizations
            && !cfg.kv_cache_in_ram
            && cfg.moe_cpu_layers == 0
            && gpu_layers == DEFAULT_GPU_LAYERS
            && cfg.vram_headroom_mb > 0
            && !has_extra_flag(&[
                "-ngl",
                "--n-gpu-layers",
                "--gpu-layers",
                "-fit",
                "--fit",
                "-fitt",
                "--fit-target",
            ]);
        if fit_with_headroom {
            args.push("-fit".into());
            args.push("on".into());
            args.push("-fitt".into());
            args.push(cfg.vram_headroom_mb.to_string());
        } else {
            args.push("-ngl".into());
            args.push(gpu_layers.to_string());
        }

        // `--jinja` and `--reasoning-format auto` ensure structured tool calls and native
        // reasoning extraction across Qwen3/3.5, DeepSeek, Gemma 4, Magistral, and gpt-oss.
        args.push("--jinja".into());
        args.push("--reasoning-format".into());
        args.push("auto".into());
        args.push("-np".into());
        args.push("1".into());

        // 512-token physical micro-batch matches llama.cpp's default for strong prompt prefill
        // speed while staying well inside Windows WDDM TDR (CUDA safe mode overrides to 128).
        if !has_extra_flag(&["-ub", "--ubatch-size"]) {
            args.push("-ub".into());
            args.push("512".into());
        }

        let is_qwen4 = is_qwen4_model_path(model_file);

        if include_optional_optimizations {
            if !has_extra_flag(&["--no-webui", "--webui"]) {
                args.push("--no-webui".into());
            }
            if is_qwen4 {
                // Qwen4 (`qwen4exp`) carries a large per-layer n-gram embedding table (PLE).
                // `--lazy-mode auto --load-mode none` enables 3-tier VRAM + RAM + lazy NVMe
                // streaming in llama.cpp b13269+ without faulting the 13+ GiB table into RAM.
                if !has_extra_flag(&["--lazy-mode"]) {
                    args.push("--lazy-mode".into());
                    args.push("auto".into());
                }
                if !has_extra_flag(&["--load-mode"]) {
                    args.push("--load-mode".into());
                    args.push("none".into());
                }
            }
            if let Some(key) = api_key
                && !key.trim().is_empty()
                && !has_extra_flag(&["--api-key"])
            {
                args.push("--api-key".into());
                args.push(key.to_string());
            }

            let wants_kv_quant = cfg.kv_cache_quant != KvCacheQuant::F16;
            if (cfg.flash_attention || wants_kv_quant) && !has_extra_flag(&["-fa", "--flash-attn"])
            {
                args.push("-fa".into());
                args.push("on".into());
            }
            if wants_kv_quant && !has_extra_flag(&["-ctk", "--cache-type-k"]) {
                args.push("-ctk".into());
                args.push(cfg.kv_cache_quant.as_flag_value().into());
            }
            if wants_kv_quant && !has_extra_flag(&["-ctv", "--cache-type-v"]) {
                args.push("-ctv".into());
                args.push(cfg.kv_cache_quant.as_flag_value().into());
            }
            if cfg.kv_cache_in_ram
                && gpu_layers != 0
                && !has_extra_flag(&["-nkvo", "--no-kv-offload", "-kvo", "--kv-offload"])
            {
                args.push("-nkvo".into());
            }
            if gpu_layers != 0
                && cfg.moe_cpu_layers != 0
                && !has_extra_flag(&[
                    "-cmoe",
                    "--cpu-moe",
                    "-ncmoe",
                    "--n-cpu-moe",
                    "-ot",
                    "--override-tensor",
                ])
            {
                if cfg.moe_cpu_layers < 0 {
                    args.push("-cmoe".into());
                } else {
                    args.push("-ncmoe".into());
                    args.push(cfg.moe_cpu_layers.to_string());
                }
            }
            if !has_extra_flag(&["-cram", "--cache-ram"]) {
                args.push("--cache-ram".into());
                args.push(cfg.ram_cache_mb.to_string());
            }
            if cfg.cache_reuse_tokens > 0 && !has_extra_flag(&["--cache-reuse"]) {
                args.push("--cache-reuse".into());
                args.push(cfg.cache_reuse_tokens.to_string());
            }
        }

        if cfg.threads > 0 {
            if !has_extra_flag(&["-t", "--threads"]) {
                args.push("-t".into());
                args.push(cfg.threads.to_string());
            }
        } else if (gpu_layers == 0 || cfg.moe_cpu_layers != 0 || is_qwen4)
            && !has_extra_flag(&["-t", "--threads", "-tb", "--threads-batch"])
        {
            // Auto-tune CPU threads for decode (physical-core estimate) and prompt prefill
            // when running on CPU or hybrid MoE RAM offload.
            let logical = std::thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(8);
            let decode_t = if logical >= 8 {
                (logical / 2).clamp(4, 16)
            } else {
                logical.max(2)
            };
            let batch_t = logical.saturating_sub(2).max(decode_t).min(32);
            args.push("-t".into());
            args.push(decode_t.to_string());
            args.push("-tb".into());
            args.push(batch_t.to_string());
        }

        if let Some(mmproj) = mmproj_file
            && !has_extra_flag(&["--mmproj"])
        {
            args.push("--mmproj".into());
            args.push(mmproj.to_string_lossy().into_owned());
            if gpu_layers == 0 {
                args.push("--no-mmproj-offload".into());
            }
        }

        args.extend(cfg.extra_args);
        args
    }
}

/// Replaces any `--api-key <secret>` value with `<redacted>` for safe diagnostics logging.
pub fn redact_launch_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut redact_next = false;
    for arg in args {
        if redact_next {
            out.push("<redacted>".to_string());
            redact_next = false;
        } else if arg.starts_with("--api-key=") {
            out.push("--api-key=<redacted>".to_string());
        } else {
            out.push(arg.clone());
            if arg == "--api-key" {
                redact_next = true;
            }
        }
    }
    out
}

fn executable_names() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &["llama-server.exe", "llama-server"]
    }
    #[cfg(not(windows))]
    {
        &["llama-server"]
    }
}

/// The small Windows MSI bundles a CPU runner. Never credit it with VRAM
/// even when the PC has a GPU. An explicitly chosen GPU runner stays eligible.
pub fn is_bundled_cpu_runner(exe: &Path) -> bool {
    exe.with_file_name("gestu-cpu-only.txt").is_file()
}

fn probe_dir_for_llama(dir: &Path, include_app_llama: bool) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    let mut subdirs = vec![dir.join("llama"), dir.join("llama").join("bin")];
    if include_app_llama {
        subdirs.push(dir.join("app").join("llama"));
    }
    subdirs.push(dir.to_path_buf());
    subdirs.push(dir.join("data"));
    subdirs.push(dir.join("bin"));

    for sub in subdirs {
        for bin in executable_names() {
            let candidate = sub.join(bin);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn probe_configured_exe_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if path.is_file() {
        Some(path)
    } else if path.is_dir() {
        probe_dir_for_llama(&path, true)
    } else {
        None
    }
}

pub const MIN_BONSAI_LLAMA_BUILD: u32 = 11_556;
pub const MIN_QWEN4_LLAMA_BUILD: u32 = 13_269;

fn is_qwen4_model_path(model: &Path) -> bool {
    model.file_name().and_then(|s| s.to_str()).is_some_and(|n| {
        let lower = n.to_ascii_lowercase();
        lower.contains("qwen4") || lower.contains("qwen3.8")
    })
}

fn llama_build(banner: &str) -> Option<u32> {
    banner.lines().find_map(|line| {
        let version = line.trim().strip_prefix("version:")?.trim();
        if let Some((_, build)) = version.split_once("(build ") {
            return build.split([',', ')', ' ']).next()?.parse().ok();
        }
        version
            .split_whitespace()
            .next()?
            .trim_start_matches('b')
            .parse()
            .ok()
    })
}

/// Probes `llama-server --version` synchronously (call from a background thread, never the UI thread).
pub fn probe_llama_server_build(exe: &Path) -> Option<u32> {
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    llama_build(&String::from_utf8_lossy(&out.stderr))
        .or_else(|| llama_build(&String::from_utf8_lossy(&out.stdout)))
}

async fn probe_llama_server_build_async(exe: &Path) -> Option<u32> {
    let mut cmd = Command::new(exe);
    cmd.arg("--version").stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    tokio::time::timeout(Duration::from_secs(5), cmd.output())
        .await
        .ok()
        .and_then(Result::ok)
        .filter(|out| out.status.success())
        .and_then(|out| {
            llama_build(&String::from_utf8_lossy(&out.stderr))
                .or_else(|| llama_build(&String::from_utf8_lossy(&out.stdout)))
        })
}

/// Checks whether the selected `llama-server` build meets known minimum requirements for
/// newer model families (e.g. Ternary Bonsai 2.5 Q2_0 Hadamard support, Qwen4 `qwen4exp`).
fn check_runner_build_advisory(build: Option<u32>, model: &Path) -> Result<(), LocalLlamaError> {
    let name = model
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let required = if name.contains("ternary-bonsai-2.5-27b") && name.contains("q2_0") {
        Some(("Ternary Bonsai 2.5 27B Q2_0", MIN_BONSAI_LLAMA_BUILD))
    } else if is_qwen4_model_path(model) {
        Some(("Qwen4 (qwen4exp)", MIN_QWEN4_LLAMA_BUILD))
    } else {
        None
    };
    let Some((label, min_build)) = required else {
        return Ok(());
    };
    if build.is_some_and(|b| b >= min_build) {
        return Ok(());
    }
    let found = build
        .map(|b| format!("found b{b}"))
        .unwrap_or_else(|| "could not verify the build".into());
    Err(LocalLlamaError::ServerStartFailed(format!(
        "{label} requires llama.cpp b{min_build} or newer ({found}). Open Settings → Local AI and click Install CUDA 12.4 (or Vulkan / CPU) to update llama-server."
    )))
}

/// Discovers `llama-server.exe` in priority order:
/// 1. Explicit `configured_path` (file or directory)
/// 2. `GESTU_LLAMA_SERVER` environment override
/// 3. Model's `.source` sidecar directory & model directory hierarchy
/// 4. Caller-injected `extra_search_dirs`
/// 5. Current app executable directory & current working directory
/// 6. Gestu storage root (`%LOCALAPPDATA%\Gestu Data`, `%LOCALAPPDATA%\Gestu`)
/// 7. System `PATH`
pub fn find_llama_server_executable(
    configured_path: Option<&str>,
    model_file: Option<&Path>,
    extra_search_dirs: &[PathBuf],
) -> Option<PathBuf> {
    // 1. Explicit setting
    if let Some(cfg) = configured_path
        && let Some(found) = probe_configured_exe_path(cfg)
    {
        return Some(found);
    }

    // 2. Environment override
    if let Ok(env_path) = std::env::var("GESTU_LLAMA_SERVER")
        && let Some(found) = probe_configured_exe_path(&env_path)
    {
        return Some(found);
    }

    // Prefer a GPU-capable runner over a bundled CPU-only runner (`gestu-cpu-only.txt`) so the
    // installer's fallback CPU binary never shadows a CUDA/Vulkan llama-server installed on the PC.
    let mut cpu_fallback_runner: Option<PathBuf> = None;
    let mut consider = |candidate: PathBuf| -> Option<PathBuf> {
        if is_bundled_cpu_runner(&candidate) {
            if cpu_fallback_runner.is_none() {
                cpu_fallback_runner = Some(candidate);
            }
            None
        } else {
            Some(candidate)
        }
    };

    // 3. Model source sidecar & parent hierarchy
    if let Some(model) = model_file {
        let mut model_dirs = Vec::new();
        if let Some(src) = read_source_package_dir(model) {
            if let Some(parent) = src.parent() {
                model_dirs.push(src.clone());
                model_dirs.push(parent.to_path_buf());
            } else {
                model_dirs.push(src);
            }
        }
        if let Some(parent) = model.parent() {
            model_dirs.push(parent.to_path_buf());
            if let Some(grand) = parent.parent() {
                model_dirs.push(grand.to_path_buf());
            }
        }
        for dir in model_dirs {
            if let Some(found) = probe_dir_for_llama(&dir, false)
                && let Some(chosen) = consider(found)
            {
                return Some(chosen);
            }
        }
    }

    // 4. Caller-injected directories
    for dir in extra_search_dirs {
        if let Some(found) = probe_dir_for_llama(dir, true)
            && let Some(chosen) = consider(found)
        {
            return Some(chosen);
        }
    }

    // 5. App executable directory & current working directory
    let mut app_dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        app_dirs.push(parent.to_path_buf());
        if let Some(grand) = parent.parent() {
            app_dirs.push(grand.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        app_dirs.push(cwd);
    }
    for dir in app_dirs {
        if let Some(found) = probe_dir_for_llama(&dir, true)
            && let Some(chosen) = consider(found)
        {
            return Some(chosen);
        }
    }

    // 6. Gestu storage roots
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA")
        && !local_app_data.trim().is_empty()
    {
        let base = PathBuf::from(local_app_data);
        for folder in ["Gestu Data", "Gestu"] {
            if let Some(found) = probe_dir_for_llama(&base.join(folder), false)
                && let Some(chosen) = consider(found)
            {
                return Some(chosen);
            }
        }
    }

    // 7. System PATH
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            for bin in executable_names() {
                let candidate = dir.join(bin);
                if candidate.is_file()
                    && let Some(chosen) = consider(candidate)
                {
                    return Some(chosen);
                }
            }
        }
    }

    cpu_fallback_runner
}

/// Strips inline `<think>...</think>` blocks emitted by models that do not separate reasoning.
pub fn strip_think_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + "<think>".len()..];
        if let Some(end) = after_open.find("</think>") {
            rest = &after_open[end + "</think>".len()..];
        } else {
            // Unclosed think block — stop stripping so we don't drop everything silently.
            out.push_str(&rest[start..]);
            return out.trim().to_string();
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

fn looks_like_unsupported_flag_error(tail: &str) -> bool {
    let lower = tail.to_ascii_lowercase();
    lower.contains("invalid argument")
        || lower.contains("unknown argument")
        || lower.contains("unrecognized option")
        || lower.contains("unknown option")
}

/// Extracts `<arch>` when `llama-server` reports `unknown model architecture: '<arch>'`.
fn extract_unknown_model_architecture(tail: &str) -> Option<String> {
    let lower = tail.to_ascii_lowercase();
    let needle = "unknown model architecture:";
    let idx = lower.find(needle)?;
    let rest = tail[idx + needle.len()..].trim_start();
    let arch = if let Some(quoted) = rest.strip_prefix('\'').or_else(|| rest.strip_prefix('"')) {
        quoted.split(['\'', '"', '|', '\n', '\r']).next()?
    } else {
        rest.split([' ', '|', '\n', '\r', ',']).next()?
    };
    let trimmed = arch.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn generate_api_key() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// Generates a persistent Bearer token for Office LAN Hub mode (`gestu-lan-...`).
pub fn generate_lan_api_key() -> String {
    format!("gestu-lan-{}", Uuid::new_v4().simple())
}

/// Detects this machine's primary non-loopback IPv4 LAN address without sending network packets.
pub fn detect_lan_ipv4() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => {
            Some(v4.to_string())
        }
        _ => None,
    }
}

/// Prebuilt official `ggml-org/llama.cpp` Windows x64 runtime backend choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlamaRuntimeBackend {
    Cuda124,
    Vulkan,
    Cpu,
}

impl LlamaRuntimeBackend {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cuda124 => "CUDA 12.4 (NVIDIA)",
            Self::Vulkan => "Vulkan (AMD / Intel / GPU)",
            Self::Cpu => "CPU AVX2 (No GPU)",
        }
    }
}

/// Recommends the best `llama-server` backend for this PC based on detected GPU hardware.
pub fn recommended_llama_runtime_backend() -> LlamaRuntimeBackend {
    if gestu_model_fit::hardware::detect(true)
        .ok()
        .and_then(|h| h.gpu)
        .is_some_and(|g| g.total >= 3072)
    {
        LlamaRuntimeBackend::Cuda124
    } else {
        LlamaRuntimeBackend::Vulkan
    }
}

/// Selects official `ggml-org/llama.cpp` Windows x64 release zip download URLs for `backend`.
pub fn select_llama_release_asset_urls(
    assets: &[(String, String)],
    backend: LlamaRuntimeBackend,
) -> Result<Vec<(String, String)>, String> {
    let find_matching = |pred: &dyn Fn(&str) -> bool| -> Option<(String, String)> {
        assets
            .iter()
            .find(|(name, _)| {
                let lower = name.to_ascii_lowercase();
                lower.ends_with(".zip") && pred(&lower)
            })
            .cloned()
    };

    let mut chosen = Vec::new();
    match backend {
        LlamaRuntimeBackend::Cuda124 => {
            let main =
                find_matching(&|n| n.contains("bin-win-cuda-12.4-x64") && !n.contains("cudart"))
                    .or_else(|| {
                        find_matching(&|n| {
                            n.contains("bin-win-cuda") && n.contains("x64") && !n.contains("cudart")
                        })
                    })
                    .ok_or_else(|| {
                        "No Windows x64 CUDA release zip found in latest llama.cpp release."
                            .to_string()
                    })?;
            chosen.push(main);
            if let Some(cudart) =
                find_matching(&|n| n.contains("cudart") && n.contains("win-cuda-12.4-x64")).or_else(
                    || {
                        find_matching(&|n| {
                            n.contains("cudart") && n.contains("win-cuda") && n.contains("x64")
                        })
                    },
                )
            {
                chosen.push(cudart);
            }
        }
        LlamaRuntimeBackend::Vulkan => {
            let main = find_matching(&|n| n.contains("bin-win-vulkan-x64")).ok_or_else(|| {
                "No Windows x64 Vulkan release zip found in latest llama.cpp release.".to_string()
            })?;
            chosen.push(main);
        }
        LlamaRuntimeBackend::Cpu => {
            let main = find_matching(&|n| n.contains("bin-win-cpu-x64"))
                .or_else(|| find_matching(&|n| n.contains("win-avx2-x64")))
                .ok_or_else(|| {
                    "No Windows x64 CPU release zip found in latest llama.cpp release.".to_string()
                })?;
            chosen.push(main);
        }
    }
    Ok(chosen)
}

/// Picks the newest non-draft `ggml-org/llama.cpp` release that actually contains Windows binary
/// zips for `backend`. Upstream publishes rolling `bXXXXX` binary releases as GitHub prereleases
/// while `/releases/latest` points to a stable tag (e.g. `v1.1.1`) containing only `nightly-tag.txt`.
pub fn select_latest_llama_release_for_backend(
    releases: &[Value],
    backend: LlamaRuntimeBackend,
) -> Result<(String, Vec<(String, String)>), String> {
    let mut last_err: Option<String> = None;
    for release in releases {
        if release
            .get("draft")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            continue;
        }
        let tag = release
            .get("tag_name")
            .and_then(|v| v.as_str())
            .unwrap_or("latest")
            .to_string();
        let assets: Vec<(String, String)> = release
            .get("assets")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| {
                        let name = a.get("name")?.as_str()?.to_string();
                        let url = a.get("browser_download_url")?.as_str()?.to_string();
                        Some((name, url))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if assets.is_empty() {
            continue;
        }
        match select_llama_release_asset_urls(&assets, backend) {
            Ok(downloads) => return Ok((tag, downloads)),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        format!(
            "No recent llama.cpp release contained Windows x64 binaries for {}.",
            backend.label()
        )
    }))
}

#[derive(Debug, Clone)]
pub struct LlamaRuntimeInstallResult {
    pub tag: String,
    pub backend: LlamaRuntimeBackend,
    pub exe_path: PathBuf,
    pub files_extracted: usize,
}

/// Downloads and extracts the latest official `ggml-org/llama.cpp` Windows x64 runtime into
/// `target_dir` (e.g. `%LOCALAPPDATA%\Gestu Data\llama`) and returns the extracted `llama-server.exe`.
pub async fn install_latest_llama_server(
    client: &Client,
    backend: LlamaRuntimeBackend,
    target_dir: &Path,
) -> Result<LlamaRuntimeInstallResult, String> {
    let releases: Vec<Value> = client
        .get("https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=15")
        .header("User-Agent", "Gestu-Desktop/3.0")
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("Failed to query llama.cpp releases: {e}"))?
        .error_for_status()
        .map_err(|e| format!("GitHub releases API error: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Invalid GitHub releases JSON: {e}"))?;

    let (tag, downloads) = select_latest_llama_release_for_backend(&releases, backend)?;
    let mut raw_zips: Vec<Vec<u8>> = Vec::with_capacity(downloads.len());
    for (name, url) in &downloads {
        let bytes = client
            .get(url)
            .header("User-Agent", "Gestu-Desktop/3.0")
            .timeout(Duration::from_secs(600))
            .send()
            .await
            .map_err(|e| format!("Failed to download {name}: {e}"))?
            .error_for_status()
            .map_err(|e| format!("HTTP error downloading {name}: {e}"))?
            .bytes()
            .await
            .map_err(|e| format!("Failed reading {name}: {e}"))?
            .to_vec();
        raw_zips.push(bytes);
    }

    let install_dir = target_dir.to_path_buf();
    let (exe_path, files_extracted) =
        tokio::task::spawn_blocking(move || -> Result<(PathBuf, usize), String> {
            std::fs::create_dir_all(&install_dir)
                .map_err(|e| format!("Failed creating {}: {e}", install_dir.display()))?;
            // Remove any legacy bundled CPU marker when installing a real runtime.
            let _ = std::fs::remove_file(install_dir.join("gestu-cpu-only.txt"));
            let mut extracted = 0usize;
            for zip_bytes in raw_zips {
                let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes))
                    .map_err(|e| format!("Invalid llama.cpp zip archive: {e}"))?;
                for i in 0..archive.len() {
                    let mut entry = archive
                        .by_index(i)
                        .map_err(|e| format!("Zip entry read error: {e}"))?;
                    if entry.is_dir() {
                        continue;
                    }
                    let Some(fname) = Path::new(entry.name()).file_name().map(|s| s.to_owned())
                    else {
                        continue;
                    };
                    let out_path = install_dir.join(fname);
                    let mut out_file = std::fs::File::create(&out_path)
                        .map_err(|e| format!("Failed writing {}: {e}", out_path.display()))?;
                    std::io::copy(&mut entry, &mut out_file)
                        .map_err(|e| format!("Failed extracting {}: {e}", out_path.display()))?;
                    extracted += 1;
                }
            }
            let exe = install_dir.join("llama-server.exe");
            if !exe.is_file() {
                return Err(format!(
                    "llama-server.exe not found after extracting to {}",
                    install_dir.display()
                ));
            }
            Ok((exe, extracted))
        })
        .await
        .map_err(|e| format!("Runtime extraction task failed: {e}"))??;

    Ok(LlamaRuntimeInstallResult {
        tag,
        backend,
        exe_path,
        files_extracted,
    })
}

fn find_free_loopback_port(start_port: u16) -> Option<u16> {
    let end = start_port.saturating_add(PORT_SCAN_RANGE);
    for port in start_port..end {
        if StdTcpListener::bind((LOOPBACK_HOST, port)).is_ok() {
            return Some(port);
        }
    }
    StdTcpListener::bind((LOOPBACK_HOST, 0))
        .ok()
        .and_then(|l| l.local_addr().ok())
        .map(|addr| addr.port())
}

#[derive(Default)]
struct ManagedServerState {
    monitor: Option<Arc<Monitor>>,
    child: Option<Child>,
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
    idle_task: Option<JoinHandle<()>>,
    idle_generation: u64,
    base_url: Option<String>,
    api_key: Option<String>,
    owns_process: bool,
    active_model_path: Option<PathBuf>,
    active_model_id: Option<String>,
    active_config: Option<LlamaLaunchConfig>,
    active_backend: Option<HardwareBackend>,
    vision_enabled: bool,
    context_window_tokens: u32,
}

impl ManagedServerState {
    fn child_is_alive(&mut self) -> bool {
        if !self.owns_process {
            return self.base_url.is_some();
        }
        match self.child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    fn kill_sync_on_drop(&mut self) {
        if let Some(idle) = self.idle_task.take() {
            idle.abort();
        }
        if self.owns_process
            && let Some(mut child) = self.child.take()
        {
            let _ = child.start_kill();
        }
        if let Some(t) = self.stdout_task.take() {
            t.abort();
        }
        if let Some(t) = self.stderr_task.take() {
            t.abort();
        }
        self.base_url = None;
        self.api_key = None;
        self.owns_process = false;
    }
}

struct LocalLlamaInner {
    client: Client,
    config: StdRwLock<LlamaLaunchConfig>,
    basalt: LocalBasaltEngine,
    safetensors: LocalSafeTensorsEngine,
    active_format: StdRwLock<LocalModelFormat>,
    on_child_spawned: StdRwLock<Option<ChildPidCallback>>,
    memory_events: MemoryEvents,
    extra_search_dirs: StdRwLock<Vec<PathBuf>>,
    reuse_probe_ports: StdRwLock<Vec<u16>>,
    base_start_port: AtomicUsize,
    health_timeout_ms: AtomicI64,
    external_attach_timeout_ms: AtomicI64,
    health_poll_interval_ms: AtomicI64,
    idle_unload_override_ms: AtomicI64,
    lifecycle: AsyncMutex<ManagedServerState>,
    /// Serializes concurrent local inference requests (e.g. parent chat + parallel subagents)
    /// so single-slot (`-np 1`) local servers never thrash KV cache or race restarts.
    inference_lock: AsyncMutex<()>,
    permitted_model: std::sync::RwLock<Option<String>>,
    dedicated_voice: AtomicBool,
    active_requests: AtomicUsize,
    last_activity_epoch_ms: AtomicI64,
    status: StdRwLock<LocalEngineStatusSnapshot>,
    logs: StdMutex<VecDeque<LocalEngineLogLine>>,
    timings_tx: watch::Sender<Option<LocalGenerationTimings>>,
    /// Engaged automatically after a CUDA / WDDM GPU driver reset (`nvlddmkm` 153 / `0xc0000409`)
    /// so restarts run with `GGML_CUDA_DISABLE_GRAPHS=1`, `>= 2048 MiB` VRAM headroom, and `-ub 128`.
    cuda_safe_mode: AtomicBool,
}

impl Drop for LocalLlamaInner {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.lifecycle.try_lock() {
            guard.kill_sync_on_drop();
        }
    }
}

/// Native local GGUF inference engine managing a loopback `llama-server` child process.
#[derive(Clone)]
pub struct LocalLlamaEngine {
    inner: Arc<LocalLlamaInner>,
}

fn basalt_overrides_from_llama_cfg(cfg: &LlamaLaunchConfig) -> (u32, String) {
    let ctx = if cfg.auto_context {
        0
    } else {
        cfg.context_tokens
    };
    let kv = match cfg.kv_cache_quant {
        KvCacheQuant::F16 => "fp16".to_string(),
        KvCacheQuant::Q8_0 | KvCacheQuant::Q4_0 => "fp8".to_string(),
    };
    (ctx, kv)
}

impl LocalLlamaEngine {
    pub fn new(client: Client, config: LlamaLaunchConfig) -> Self {
        let (timings_tx, _) = watch::channel(None);
        let normalized = config.normalized();
        let (basalt_ctx, basalt_kv) = basalt_overrides_from_llama_cfg(&normalized);
        let basalt = LocalBasaltEngine::new(
            client.clone(),
            BasaltLaunchConfig {
                context_tokens: basalt_ctx,
                kv_cache_mode: basalt_kv,
                ..Default::default()
            },
        );
        let safetensors =
            LocalSafeTensorsEngine::new(client.clone(), SafeTensorsLaunchConfig::default());
        Self {
            inner: Arc::new(LocalLlamaInner {
                client,
                config: StdRwLock::new(normalized),
                basalt,
                safetensors,
                active_format: StdRwLock::new(LocalModelFormat::Gguf),
                on_child_spawned: StdRwLock::new(None),
                memory_events: MemoryEvents::default(),
                extra_search_dirs: StdRwLock::new(Vec::new()),
                reuse_probe_ports: StdRwLock::new(DEFAULT_REUSE_PORTS.to_vec()),
                base_start_port: AtomicUsize::new(DEFAULT_SERVER_PORT as usize),
                health_timeout_ms: AtomicI64::new(DEFAULT_HEALTH_TIMEOUT.as_millis() as i64),
                external_attach_timeout_ms: AtomicI64::new(
                    DEFAULT_EXTERNAL_ATTACH_TIMEOUT.as_millis() as i64,
                ),
                health_poll_interval_ms: AtomicI64::new(
                    DEFAULT_HEALTH_POLL_INTERVAL.as_millis() as i64
                ),
                idle_unload_override_ms: AtomicI64::new(0),
                lifecycle: AsyncMutex::new(ManagedServerState::default()),
                inference_lock: AsyncMutex::new(()),
                permitted_model: Default::default(),
                dedicated_voice: AtomicBool::new(false),
                active_requests: AtomicUsize::new(0),
                last_activity_epoch_ms: AtomicI64::new(Utc::now().timestamp_millis()),
                status: StdRwLock::new(LocalEngineStatusSnapshot::default()),
                logs: StdMutex::new(VecDeque::with_capacity(LOG_BUFFER_LINES)),
                timings_tx,
                cuda_safe_mode: AtomicBool::new(false),
            }),
        }
    }

    /// Registers an optional callback invoked with each spawned local server PID
    /// (for attaching to `WindowsJobObject`).
    pub fn with_child_pid_callback(self, cb: ChildPidCallback) -> Self {
        self.set_child_pid_callback(Some(cb));
        self
    }

    pub fn set_child_pid_callback(&self, cb: Option<ChildPidCallback>) {
        self.inner.basalt.set_child_pid_callback(cb.clone());
        self.inner.safetensors.set_child_pid_callback(cb.clone());
        *write_recover(&self.inner.on_child_spawned) = cb;
    }

    /// A new reading requests a refresh. An unload also carries a user-facing reason.
    pub fn set_memory_callback(&self, cb: Arc<dyn Fn(Option<String>) + Send + Sync>) {
        self.inner.basalt.set_memory_callback(cb.clone());
        self.inner.safetensors.set_memory_callback(cb.clone());
        self.inner.memory_events.set(cb);
    }

    pub fn set_basalt_exe_path(&self, path: String) {
        self.inner.basalt.set_basalt_exe_path(path);
    }

    pub fn set_safetensors_runtime_cmd(&self, cmd: String) {
        self.inner.safetensors.set_runtime_cmd(cmd);
    }

    pub fn active_format(&self) -> LocalModelFormat {
        *read_recover(&self.inner.active_format)
    }

    pub fn basalt_engine(&self) -> &LocalBasaltEngine {
        &self.inner.basalt
    }

    pub fn safetensors_engine(&self) -> &LocalSafeTensorsEngine {
        &self.inner.safetensors
    }

    pub fn with_extra_search_dirs(self, dirs: Vec<PathBuf>) -> Self {
        *write_recover(&self.inner.extra_search_dirs) = dirs;
        self
    }

    pub fn with_health_timeouts(
        self,
        health_timeout: Duration,
        external_attach_timeout: Duration,
        poll_interval: Duration,
    ) -> Self {
        self.inner
            .health_timeout_ms
            .store(health_timeout.as_millis().max(1) as i64, Ordering::SeqCst);
        self.inner.external_attach_timeout_ms.store(
            external_attach_timeout.as_millis().max(1) as i64,
            Ordering::SeqCst,
        );
        self.inner
            .health_poll_interval_ms
            .store(poll_interval.as_millis().max(10) as i64, Ordering::SeqCst);
        self
    }

    /// Overrides the idle-unload timer duration (for deterministic testing). `None` restores config minutes.
    pub fn with_idle_unload_override(self, duration: Option<Duration>) -> Self {
        let ms = duration.map(|d| d.as_millis().max(1) as i64).unwrap_or(0);
        self.inner
            .idle_unload_override_ms
            .store(ms, Ordering::SeqCst);
        self
    }

    pub fn is_cuda_safe_mode(&self) -> bool {
        self.inner.cuda_safe_mode.load(Ordering::SeqCst)
    }

    pub fn set_cuda_safe_mode(&self, enabled: bool) {
        self.inner.cuda_safe_mode.store(enabled, Ordering::SeqCst);
    }

    pub fn config(&self) -> LlamaLaunchConfig {
        read_recover(&self.inner.config).clone()
    }

    pub(crate) fn runner_search_dirs(&self) -> Vec<PathBuf> {
        read_recover(&self.inner.extra_search_dirs).clone()
    }

    pub(crate) fn effective_launch_config(&self) -> LlamaLaunchConfig {
        let mut cfg = self.config();
        if self.is_cuda_safe_mode() {
            cfg.vram_headroom_mb = cfg.vram_headroom_mb.max(SAFE_MODE_VRAM_HEADROOM_MB);
            let has_ub = cfg.extra_args.iter().any(|a| {
                let low = a.to_ascii_lowercase();
                low == "-ub"
                    || low == "--ubatch-size"
                    || low.starts_with("-ub=")
                    || low.starts_with("--ubatch-size=")
            });
            if !has_ub {
                cfg.extra_args.push("-ub".into());
                cfg.extra_args.push("128".into());
            }
        }
        cfg
    }

    pub fn update_config(&self, config: LlamaLaunchConfig) {
        let normalized = config.normalized();
        let (basalt_ctx, basalt_kv) = basalt_overrides_from_llama_cfg(&normalized);
        self.inner
            .basalt
            .set_launch_overrides(basalt_ctx, basalt_kv);
        *write_recover(&self.inner.config) = normalized;
    }

    pub fn status_snapshot(&self) -> LocalEngineStatusSnapshot {
        match self.active_format() {
            LocalModelFormat::Basalt => self.inner.basalt.status_snapshot(),
            LocalModelFormat::SafeTensors => self.inner.safetensors.status_snapshot(),
            LocalModelFormat::Gguf => read_recover(&self.inner.status).clone(),
        }
    }

    /// Returns `true` while an inference or warmup request is actively running on this local
    /// engine (used by the conversational voice narrator to avoid contending with slot 0).
    pub fn is_busy(&self) -> bool {
        self.inner.active_requests.load(Ordering::SeqCst) > 0
    }

    pub fn last_timings(&self) -> Option<LocalGenerationTimings> {
        self.inner.timings_tx.borrow().clone()
    }

    pub fn subscribe_timings(&self) -> watch::Receiver<Option<LocalGenerationTimings>> {
        self.inner.timings_tx.subscribe()
    }

    pub fn discover_models(&self) -> Vec<DownloadedLocalModel> {
        let cfg = self.config();
        discover_gguf_models_in(&cfg.effective_models_dir(), &cfg.extra_model_dirs)
    }

    pub fn discover_model_entries(&self) -> Vec<LocalModelEntry> {
        let cfg = self.config();
        discover_local_model_entries_in(&cfg.effective_models_dir(), &cfg.extra_model_dirs)
    }

    pub fn import_model(
        &self,
        source_path: &Path,
    ) -> Result<DownloadedLocalModel, LocalLlamaError> {
        import_gguf_model(source_path, &self.config().effective_models_dir())
    }

    pub fn delete_model(&self, model_id_or_name: &str) -> Result<bool, LocalLlamaError> {
        delete_local_model(&self.config().effective_models_dir(), model_id_or_name)
    }

    /// Thread-safe snapshot of the newest captured log lines (oldest first, bounded to 400 lines).
    pub fn snapshot_logs(&self, limit: usize) -> Vec<LocalEngineLogLine> {
        let guard = lock_recover(&self.inner.logs);
        let len = guard.len();
        let skip = if limit > 0 && limit < len {
            len - limit
        } else {
            0
        };
        guard.iter().skip(skip).cloned().collect()
    }

    pub fn record_log(&self, source: LocalEngineLogSource, text: &str) {
        Self::record_log_inner(&self.inner.logs, source, text);
    }

    fn record_log_inner(
        logs: &StdMutex<VecDeque<LocalEngineLogLine>>,
        source: LocalEngineLogSource,
        text: &str,
    ) {
        let now = Utc::now().timestamp_millis();
        let mut guard = lock_recover(&logs);
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if guard.len() >= LOG_BUFFER_LINES {
                guard.pop_front();
            }
            guard.push_back(LocalEngineLogLine {
                timestamp_epoch_ms: now,
                source,
                text: trimmed.to_string(),
            });
        }
    }

    fn touch_activity(&self) {
        self.inner
            .last_activity_epoch_ms
            .store(Utc::now().timestamp_millis(), Ordering::SeqCst);
    }

    fn update_status_from_state(
        &self,
        state: &ManagedServerState,
        engine_state: LocalEngineState,
        last_error: Option<String>,
        redacted_args: Option<Vec<String>>,
    ) {
        let mut s = write_recover(&self.inner.status);
        s.state = engine_state;
        s.active_model_id = state.active_model_id.clone();
        s.active_model_path = state.active_model_path.clone();
        s.active_server_url = state.base_url.clone();
        s.active_backend = state.active_backend;
        s.is_managed_process = state.owns_process;
        s.vision_enabled = state.vision_enabled;
        s.context_window_tokens = state.context_window_tokens;
        s.last_error = last_error;
        s.memory_status = None;
        if let Some(args) = redacted_args {
            s.last_launch_args_redacted = args;
        }
    }

    /// Ensures a healthy local server is running (or attached externally) for `model_id_or_path`
    /// across GGUF (`llama-server`), Basalt/Adamant (`.basalt`), and SafeTensors directories.
    pub async fn ensure_started(
        &self,
        model_id_or_path: &str,
        cancel_rx: Option<&watch::Receiver<bool>>,
    ) -> Result<LocalEngineStatusSnapshot, LocalLlamaError> {
        // A picker warm-up must not replace a server underneath a streaming
        // request. stream_chat already holds this lock across its retry loop.
        let _guard = tokio::select! {
            biased;
            _ = wait_for_cancelled(cancel_rx) => return Err(LocalLlamaError::Cancelled),
            guard = self.inner.inference_lock.lock() => guard,
        };
        self.ensure_started_locked(model_id_or_path, cancel_rx)
            .await
    }

    async fn ensure_started_locked(
        &self,
        model_id_or_path: &str,
        cancel_rx: Option<&watch::Receiver<bool>>,
    ) -> Result<LocalEngineStatusSnapshot, LocalLlamaError> {
        if is_cancelled(cancel_rx) {
            return Err(LocalLlamaError::Cancelled);
        }

        let cfg = self.effective_launch_config();
        self.check_selection(model_id_or_path)?;

        // Dispatch `.basalt` packs and HuggingFace SafeTensors directories to their dedicated
        // loopback engines (unless an external server URL is explicitly overriding local spawning).
        if cfg.external_server_url.is_empty()
            && let Some(resolved) = resolve_local_model_in(
                &cfg.effective_models_dir(),
                &cfg.extra_model_dirs,
                model_id_or_path,
            )
            && resolved.format != LocalModelFormat::Gguf
        {
            {
                let mut state = self.inner.lifecycle.lock().await;
                Self::shutdown_state_locked(&mut state, &self.inner.logs, true).await;
                self.update_status_from_state(
                    &state,
                    LocalEngineState::Uninitialized,
                    None,
                    Some(Vec::new()),
                );
            }
            return match resolved.format {
                LocalModelFormat::Basalt => {
                    self.inner.safetensors.shutdown().await;
                    *write_recover(&self.inner.active_format) = LocalModelFormat::Basalt;
                    self.inner
                        .basalt
                        .ensure_started(&resolved.file_path, cancel_rx)
                        .await
                }
                LocalModelFormat::SafeTensors => {
                    *write_recover(&self.inner.active_format) = LocalModelFormat::SafeTensors;
                    self.inner
                        .safetensors
                        .ensure_started(&resolved.file_path, Some(&self.inner.basalt), cancel_rx)
                        .await
                }
                LocalModelFormat::Gguf => unreachable!(),
            };
        }

        // Switching back to GGUF: unload any active Basalt/SafeTensors process first.
        if self.active_format() != LocalModelFormat::Gguf {
            self.inner.basalt.shutdown().await;
            self.inner.safetensors.shutdown().await;
            *write_recover(&self.inner.active_format) = LocalModelFormat::Gguf;
        }

        let mut state = self.inner.lifecycle.lock().await;

        // 1. External server URL takes precedence over local process management.
        if !cfg.external_server_url.is_empty() {
            let external = cfg.external_server_url.clone();
            let ext_key = (!cfg.external_server_api_key.is_empty())
                .then(|| cfg.external_server_api_key.clone());
            if state.base_url.as_deref() == Some(external.as_str())
                && state.api_key == ext_key
                && !state.owns_process
            {
                self.touch_activity();
                return Ok(self.status_snapshot());
            }
            Self::shutdown_state_locked(&mut state, &self.inner.logs, true).await;
            self.update_status_from_state(
                &state,
                LocalEngineState::Initializing,
                None,
                Some(Vec::new()),
            );
            self.record_log(
                LocalEngineLogSource::Lifecycle,
                &format!(
                    "attaching to external llama-server at {external}{}",
                    if ext_key.is_some() {
                        " (with Bearer auth)"
                    } else {
                        ""
                    }
                ),
            );
            let timeout = Duration::from_millis(
                self.inner.external_attach_timeout_ms.load(Ordering::SeqCst) as u64,
            );
            let poll = Duration::from_millis(
                self.inner.health_poll_interval_ms.load(Ordering::SeqCst) as u64,
            );
            let healthy = wait_for_healthy(
                &self.inner.client,
                None,
                &external,
                ext_key.as_deref(),
                timeout,
                poll,
                cancel_rx,
            )
            .await?;
            if !healthy {
                let err = LocalLlamaError::ServerStartFailed(format!(
                    "External llama-server at {external} did not become healthy"
                ));
                self.update_status_from_state(
                    &state,
                    LocalEngineState::Error,
                    Some(err.to_string()),
                    None,
                );
                return Err(err);
            }
            let (vision, n_ctx) = probe_server_props(
                &self.inner.client,
                &external,
                ext_key.as_deref(),
                &self.inner.logs,
            )
            .await;
            state.base_url = Some(external);
            state.api_key = ext_key;
            state.owns_process = false;
            state.active_model_id = if model_id_or_path.trim().is_empty() {
                Some("external".to_string())
            } else {
                Some(model_id_or_path.trim().to_string())
            };
            state.active_model_path = None;
            state.active_config = Some(cfg.clone());
            state.active_backend = Some(cfg.preferred_backend());
            state.vision_enabled = vision;
            state.context_window_tokens = if n_ctx > 0 { n_ctx } else { cfg.context_tokens };
            self.touch_activity();
            self.update_status_from_state(&state, LocalEngineState::Ready, None, Some(Vec::new()));
            return Ok(self.status_snapshot());
        }

        // 2. Resolve the requested `.gguf` file on disk.
        let cuda_safe_mode = self.is_cuda_safe_mode();
        let models_dir = cfg.effective_models_dir();
        let model_path =
            resolve_model_path_in(&models_dir, &cfg.extra_model_dirs, model_id_or_path)
                .ok_or_else(|| LocalLlamaError::ModelNotFound(model_id_or_path.to_string()))?;
        let canonical_model = strip_windows_verbatim_prefix(
            &std::fs::canonicalize(&model_path).unwrap_or_else(|_| model_path.clone()),
        );
        let model_path = canonical_model.clone();
        let model_id = if model_id_or_path.trim().is_empty() {
            model_path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| format!("{CUSTOM_MODEL_ID_PREFIX}{s}"))
                .unwrap_or_else(|| "local-gguf".to_string())
        } else {
            model_id_or_path.trim().to_string()
        };

        // Fast path: already serving this exact model & config and process is healthy.
        if state.active_model_path.as_ref() == Some(&canonical_model)
            && state.active_config.as_ref() == Some(&cfg)
            && state.child_is_alive()
            && state.base_url.is_some()
        {
            self.touch_activity();
            return Ok(self.status_snapshot());
        }

        // Shut down any previous managed server before switching model or launch config.
        Self::shutdown_state_locked(&mut state, &self.inner.logs, true).await;
        self.update_status_from_state(&state, LocalEngineState::Initializing, None, None);

        // 3. Optionally reuse an already-running loopback llama-server serving the exact file.
        if cfg.reuse_existing_server {
            let ports = read_recover(&self.inner.reuse_probe_ports).clone();
            if let Some(reused_url) =
                find_healthy_matching_server(&self.inner.client, &model_path, &ports, cancel_rx)
                    .await?
            {
                self.record_log(
                    LocalEngineLogSource::Lifecycle,
                    &format!("reusing existing llama-server at {reused_url}"),
                );
                let (vision, n_ctx) =
                    probe_server_props(&self.inner.client, &reused_url, None, &self.inner.logs)
                        .await;
                state.base_url = Some(reused_url);
                state.api_key = None;
                state.owns_process = false;
                state.active_model_path = Some(canonical_model);
                state.active_model_id = Some(model_id);
                state.active_config = Some(cfg.clone());
                state.active_backend = Some(cfg.preferred_backend());
                state.vision_enabled = vision;
                state.context_window_tokens = if n_ctx > 0 { n_ctx } else { cfg.context_tokens };
                self.touch_activity();
                self.update_status_from_state(
                    &state,
                    LocalEngineState::Ready,
                    None,
                    Some(Vec::new()),
                );
                return Ok(self.status_snapshot());
            }
        }

        // 4. Locate llama-server binary and spawn managed child with GPU -> CPU fallback.
        let extra_dirs = self.runner_search_dirs();
        let exe = find_llama_server_executable(
            Some(cfg.server_executable_path.as_str()),
            Some(&model_path),
            &extra_dirs,
        )
        .ok_or(LocalLlamaError::ExecutableNotFound)?;
        let runner_build = probe_llama_server_build_async(&exe).await;
        if let Err(advisory) = check_runner_build_advisory(runner_build, &model_path) {
            let msg = format!("Runner version advisory: {advisory}");
            warn!("{msg}");
            self.record_log(LocalEngineLogSource::Lifecycle, &msg);
        }

        let mmproj_file = if cfg.vision_projector_enabled {
            find_mmproj_file(&model_path)
        } else {
            None
        };

        let candidates: Vec<(i32, HardwareBackend)> =
            if cfg.gpu_layers == 0 || is_bundled_cpu_runner(&exe) {
                vec![(0, HardwareBackend::Cpu)]
            } else if cfg.cpu_fallback {
                vec![
                    (cfg.gpu_layers, HardwareBackend::Gpu),
                    (0, HardwareBackend::Cpu),
                ]
            } else {
                vec![(cfg.gpu_layers, HardwareBackend::Gpu)]
            };

        let start_port = self.inner.base_start_port.load(Ordering::SeqCst) as u16;
        let health_timeout =
            Duration::from_millis(self.inner.health_timeout_ms.load(Ordering::SeqCst) as u64);
        let poll_interval =
            Duration::from_millis(self.inner.health_poll_interval_ms.load(Ordering::SeqCst) as u64);
        let pid_cb = read_recover(&self.inner.on_child_spawned).clone();

        let mut mmproj_failed = false;
        let mut optional_flags_unsupported = false;
        let mut last_error: Option<LocalLlamaError> = None;
        let _start = crate::model_fit::START.lock().await;

        for (gpu_layers, target_backend) in candidates {
            let mut try_with_mmproj = mmproj_file.is_some() && !mmproj_failed;
            loop {
                if is_cancelled(cancel_rx) {
                    self.update_status_from_state(
                        &state,
                        LocalEngineState::Uninitialized,
                        None,
                        None,
                    );
                    return Err(LocalLlamaError::Cancelled);
                }

                let projector = if try_with_mmproj {
                    mmproj_file.as_ref()
                } else {
                    None
                };
                let adapted = crate::model_fit::adapt_gguf_launch(
                    model_path.clone(),
                    projector.cloned(),
                    cfg.clone(),
                    gpu_layers,
                    !optional_flags_unsupported,
                )
                .await;
                if is_cancelled(cancel_rx) {
                    self.update_status_from_state(
                        &state,
                        LocalEngineState::Uninitialized,
                        None,
                        None,
                    );
                    return Err(LocalLlamaError::Cancelled);
                }
                let mut launch_cfg = cfg.clone();
                match adapted {
                    Ok(res) => {
                        self.record_log(LocalEngineLogSource::Lifecycle, &res.plan.explanation);
                        if let Some(note) = &res.note {
                            self.record_log(LocalEngineLogSource::Lifecycle, note);
                        }
                        launch_cfg.context_tokens = res.context_tokens;
                        launch_cfg.moe_cpu_layers = res.moe_cpu_layers;
                    }
                    Err(err) => {
                        self.record_log(
                            LocalEngineLogSource::Lifecycle,
                            &format!("Memory estimate advisory unavailable: {err}"),
                        );
                    }
                }
                let port = find_free_loopback_port(start_port).ok_or_else(|| {
                    LocalLlamaError::ServerStartFailed(format!(
                        "No free loopback port available starting at {start_port}"
                    ))
                })?;
                let started_url = format!("http://{LOOPBACK_HOST}:{port}");
                let launch_api_key = if launch_cfg.share_on_lan {
                    let key = if launch_cfg.lan_api_key.is_empty() {
                        generate_lan_api_key()
                    } else {
                        launch_cfg.lan_api_key.clone()
                    };
                    if let Some(ip) = detect_lan_ipv4() {
                        self.record_log(
                            LocalEngineLogSource::Lifecycle,
                            &format!(
                                "Office LAN Hub active at http://{ip}:{port} (Bearer auth enforced)"
                            ),
                        );
                    }
                    Some(key)
                } else if !optional_flags_unsupported {
                    Some(generate_api_key())
                } else {
                    None
                };
                let args = launch_cfg.build_launch_args(
                    &model_path,
                    projector.map(PathBuf::as_path),
                    port,
                    gpu_layers,
                    launch_api_key.as_deref(),
                    !optional_flags_unsupported,
                );
                let redacted = redact_launch_args(&args);
                self.record_log(
                    LocalEngineLogSource::Lifecycle,
                    &format!(
                        "launch: {} port={port} ngl={gpu_layers} ctx={} moe_cpu={} fa={} kv={}",
                        exe.file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("llama-server"),
                        launch_cfg.context_tokens,
                        launch_cfg.moe_cpu_layers,
                        launch_cfg.flash_attention && !optional_flags_unsupported,
                        if gpu_layers != 0 && !optional_flags_unsupported {
                            launch_cfg.kv_cache_quant.as_flag_value()
                        } else {
                            "f16"
                        }
                    ),
                );

                let mut cmd = Command::new(&exe);
                cmd.args(&args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true);
                if cuda_safe_mode && gpu_layers != 0 {
                    cmd.env("GGML_CUDA_DISABLE_GRAPHS", "1");
                }
                if let Some(work_dir) = exe.parent().or_else(|| model_path.parent()) {
                    cmd.current_dir(work_dir);
                }
                #[cfg(windows)]
                {
                    cmd.creation_flags(CREATE_NO_WINDOW);
                }

                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        self.record_log(
                            LocalEngineLogSource::Lifecycle,
                            &format!("spawn failed: {e}"),
                        );
                        last_error = Some(LocalLlamaError::ServerStartFailed(format!(
                            "Failed to spawn {}: {e}",
                            exe.display()
                        )));
                        break;
                    }
                };

                if let Some(pid) = child.id()
                    && let Some(cb) = &pid_cb
                {
                    cb(pid);
                }

                let stdout_task = child
                    .stdout
                    .take()
                    .map(|out| spawn_log_drainer(out, self.inner.clone()));
                let stderr_task = child
                    .stderr
                    .take()
                    .map(|err| spawn_log_drainer(err, self.inner.clone()));

                let ready_res: Result<Option<(bool, u32)>, LocalLlamaError> = async {
                    if !wait_for_healthy(
                        &self.inner.client,
                        Some(&mut child),
                        &started_url,
                        launch_api_key.as_deref(),
                        health_timeout,
                        poll_interval,
                        cancel_rx,
                    )
                    .await?
                    {
                        return Ok(None);
                    }
                    Ok(Some(
                        probe_server_props(
                            &self.inner.client,
                            &started_url,
                            launch_api_key.as_deref(),
                            &self.inner.logs,
                        )
                        .await,
                    ))
                }
                .await;

                match ready_res {
                    Ok(Some((vision, n_ctx))) => {
                        info!(url = %started_url, backend = ?target_backend, "local llama-server ready");
                        self.record_log(
                            LocalEngineLogSource::Lifecycle,
                            &format!("ready at {started_url} (backend={target_backend:?})"),
                        );
                        state.child = Some(child);
                        state.stdout_task = stdout_task;
                        state.stderr_task = stderr_task;
                        state.base_url = Some(started_url);
                        state.api_key = launch_api_key;
                        state.owns_process = true;
                        state.monitor = Some(Monitor::spawn(
                            &self.inner,
                            gpu_layers != 0,
                            Self::memory_tick,
                        ));
                        state.active_model_path = Some(canonical_model);
                        state.active_model_id = Some(model_id);
                        state.active_config = Some(cfg.clone());
                        state.active_backend = Some(target_backend);
                        state.vision_enabled = vision;
                        state.context_window_tokens = if n_ctx > 0 {
                            n_ctx
                        } else {
                            launch_cfg.context_tokens
                        };

                        self.touch_activity();
                        state.idle_generation = state.idle_generation.wrapping_add(1);
                        let generation = state.idle_generation;
                        state.idle_task = self.spawn_idle_watchdog(&cfg, generation);
                        self.update_status_from_state(
                            &state,
                            LocalEngineState::Ready,
                            None,
                            Some(redacted),
                        );
                        return Ok(self.status_snapshot());
                    }
                    Ok(None) => {
                        let exit_status = child.try_wait().ok().flatten();
                        terminate_child_and_drainers(
                            child,
                            stdout_task,
                            stderr_task,
                            DEFAULT_SHUTDOWN_WAIT,
                        )
                        .await;

                        let tail = self
                            .snapshot_logs(12)
                            .into_iter()
                            .map(|l| l.text)
                            .collect::<Vec<_>>()
                            .join(" | ");
                        let msg = match exit_status {
                            Some(code) if !tail.is_empty() => {
                                format!("llama-server exited ({code}) on port {port}: {tail}")
                            }
                            Some(code) => {
                                format!("llama-server exited ({code}) on port {port}")
                            }
                            None if !tail.is_empty() => format!(
                                "llama-server failed to become healthy on port {port}: {tail}"
                            ),
                            None => {
                                format!("llama-server timed out becoming healthy on port {port}")
                            }
                        };
                        self.record_log(LocalEngineLogSource::Lifecycle, &msg);
                        if exit_status.is_some()
                            && let Some(arch) = extract_unknown_model_architecture(&tail)
                        {
                            let build_desc = runner_build
                                .map(|b| format!("build b{b}"))
                                .unwrap_or_else(|| "unknown build".into());
                            let friendly = format!(
                                "Active llama-server ({}, {build_desc}) does not support model architecture '{arch}'. Open Settings → Local AI and click Install CUDA 12.4 (or Vulkan / CPU) to update to the latest llama.cpp runtime.\n\n{msg}",
                                exe.display()
                            );
                            let err = LocalLlamaError::ServerStartFailed(friendly);
                            self.update_status_from_state(
                                &state,
                                LocalEngineState::Error,
                                Some(err.to_string()),
                                None,
                            );
                            return Err(err);
                        }
                        last_error = Some(LocalLlamaError::ServerStartFailed(msg));

                        if exit_status.is_some()
                            && !optional_flags_unsupported
                            && looks_like_unsupported_flag_error(&tail)
                        {
                            optional_flags_unsupported = true;
                            self.record_log(
                                LocalEngineLogSource::Lifecycle,
                                "server rejected an optimization flag; retrying with baseline flags",
                            );
                            continue;
                        }
                        if exit_status.is_some() && try_with_mmproj && !mmproj_failed {
                            mmproj_failed = true;
                            try_with_mmproj = false;
                            self.record_log(
                                LocalEngineLogSource::Lifecycle,
                                "server exited while loading vision projector; retrying without --mmproj",
                            );
                            continue;
                        }
                        break;
                    }
                    Err(err) => {
                        terminate_child_and_drainers(
                            child,
                            stdout_task,
                            stderr_task,
                            DEFAULT_SHUTDOWN_WAIT,
                        )
                        .await;
                        if let LocalLlamaError::MemoryPressure(reason) = &err {
                            self.record_log(LocalEngineLogSource::Lifecycle, reason);
                            self.update_status_from_state(
                                &state,
                                LocalEngineState::Error,
                                Some(reason.clone()),
                                None,
                            );
                            self.inner.memory_events.notify(Some(reason.clone()));
                        } else {
                            self.update_status_from_state(
                                &state,
                                LocalEngineState::Uninitialized,
                                None,
                                None,
                            );
                        }
                        return Err(err);
                    }
                }
            }
        }

        let err = last_error.unwrap_or_else(|| {
            LocalLlamaError::ServerStartFailed(format!(
                "Failed to start llama-server for {}",
                model_path.display()
            ))
        });
        self.update_status_from_state(&state, LocalEngineState::Error, Some(err.to_string()), None);
        Err(err)
    }

    async fn memory_tick(
        inner: Arc<LocalLlamaInner>,
        monitor: Arc<Monitor>,
        sample: gestu_model_fit::pressure::Reading,
    ) {
        let engine = Self { inner };
        let Ok(mut state) = engine.inner.lifecycle.try_lock() else {
            return;
        };
        if !state.owns_process || state.child.is_none() || !monitor.current(&state.monitor) {
            return;
        }
        if state
            .child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(Some(_))))
        {
            // The server exited independently. Retain normal crash recovery semantics.
            Self::shutdown_state_locked(&mut state, &engine.inner.logs, true).await;
            engine.update_status_from_state(
                &state,
                LocalEngineState::Error,
                Some("Local runner exited.".into()),
                None,
            );
            drop(state);
            engine.inner.memory_events.notify(None);
            return;
        }
        let reason = monitor.evaluate(sample, &engine.inner.status);
        if let Some(message) = &reason {
            engine.record_log(LocalEngineLogSource::Lifecycle, message);
            Self::shutdown_state_locked(&mut state, &engine.inner.logs, true).await;
            engine.update_status_from_state(
                &state,
                LocalEngineState::Uninitialized,
                None,
                Some(Vec::new()),
            );
            write_recover(&engine.inner.status).memory_status = Some(message.clone());
        }
        drop(state);
        engine.inner.memory_events.notify(reason);
    }

    fn spawn_idle_watchdog(
        &self,
        cfg: &LlamaLaunchConfig,
        generation: u64,
    ) -> Option<JoinHandle<()>> {
        let override_ms = self.inner.idle_unload_override_ms.load(Ordering::SeqCst);
        let idle_duration = if override_ms > 0 {
            Duration::from_millis(override_ms as u64)
        } else if cfg.idle_unload_minutes > 0 {
            Duration::from_secs(u64::from(cfg.idle_unload_minutes) * 60)
        } else {
            return None;
        };

        let check_interval = (idle_duration / 4)
            .max(Duration::from_millis(25))
            .min(Duration::from_secs(15));
        let weak = Arc::downgrade(&self.inner);

        Some(tokio::spawn(async move {
            loop {
                tokio::time::sleep(check_interval).await;
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                if inner.active_requests.load(Ordering::SeqCst) > 0 {
                    continue;
                }
                let last = inner.last_activity_epoch_ms.load(Ordering::SeqCst);
                let elapsed_ms = (Utc::now().timestamp_millis() - last).max(0) as u64;
                if elapsed_ms >= idle_duration.as_millis() as u64 {
                    let engine = LocalLlamaEngine { inner };
                    if engine.shutdown_if_idle(idle_duration, generation).await {
                        break;
                    }
                }
            }
        }))
    }

    /// Re-verifies generation, active requests, and idle elapsed time under the lifecycle lock
    /// before unloading, avoiding TOCTOU races and without self-aborting the watchdog task.
    /// Returns `true` when the watchdog should exit (either unloaded or superseded).
    async fn shutdown_if_idle(&self, idle_duration: Duration, expected_generation: u64) -> bool {
        let mut state = self.inner.lifecycle.lock().await;
        if state.idle_generation != expected_generation || state.base_url.is_none() {
            return true;
        }
        if self.inner.active_requests.load(Ordering::SeqCst) > 0 {
            return false;
        }
        let last = self.inner.last_activity_epoch_ms.load(Ordering::SeqCst);
        let elapsed_ms = (Utc::now().timestamp_millis() - last).max(0) as u64;
        if elapsed_ms < idle_duration.as_millis() as u64 {
            return false;
        }

        self.record_log(
            LocalEngineLogSource::Lifecycle,
            "unloading idle llama-server",
        );
        // Do NOT abort `state.idle_task` because we are executing inside it; just take/drop it.
        Self::shutdown_state_locked(&mut state, &self.inner.logs, false).await;
        self.update_status_from_state(
            &state,
            LocalEngineState::Uninitialized,
            None,
            Some(Vec::new()),
        );
        true
    }

    /// Cleanly and deadlock-free shuts down any managed local server process (GGUF, Basalt, or
    /// SafeTensors) and drains pipes.
    async fn shutdown_gguf_only(&self) {
        let mut state = self.inner.lifecycle.lock().await;
        if state.child.is_some() || state.base_url.is_some() {
            Self::shutdown_state_locked(&mut state, &self.inner.logs, true).await;
            self.update_status_from_state(
                &state,
                LocalEngineState::Uninitialized,
                None,
                Some(Vec::new()),
            );
        }
    }

    pub async fn shutdown(&self) {
        self.inner.basalt.shutdown().await;
        self.inner.safetensors.shutdown().await;
        *write_recover(&self.inner.active_format) = LocalModelFormat::Gguf;
        let mut state = self.inner.lifecycle.lock().await;
        Self::shutdown_state_locked(&mut state, &self.inner.logs, true).await;
        self.update_status_from_state(
            &state,
            LocalEngineState::Uninitialized,
            None,
            Some(Vec::new()),
        );
    }

    async fn shutdown_state_locked(
        state: &mut ManagedServerState,
        logs: &StdMutex<VecDeque<LocalEngineLogLine>>,
        abort_idle_task: bool,
    ) {
        state.idle_generation = state.idle_generation.wrapping_add(1);
        if let Some(idle) = state.idle_task.take()
            && abort_idle_task
        {
            idle.abort();
        }
        let owns = state.owns_process;
        state.monitor = None;
        let child = state.child.take();
        let stdout_task = state.stdout_task.take();
        let stderr_task = state.stderr_task.take();

        state.base_url = None;
        state.api_key = None;
        state.owns_process = false;
        state.active_model_path = None;
        state.active_model_id = None;
        state.active_config = None;
        state.active_backend = None;
        state.vision_enabled = false;
        state.context_window_tokens = 0;

        if owns && let Some(child) = child {
            terminate_child_and_drainers(child, stdout_task, stderr_task, DEFAULT_SHUTDOWN_WAIT)
                .await;
            Self::record_log_inner(logs, LocalEngineLogSource::Lifecycle, "stopped");
        } else {
            if let Some(t) = stdout_task {
                t.abort();
            }
            if let Some(t) = stderr_task {
                t.abort();
            }
        }
    }

    /// Streams one chat completion turn against the managed (or external) `llama-server`.
    /// Automatically starts/reuses the server if needed and recovers once from a mid-idle crash.
    pub async fn stream_chat<F>(
        &self,
        req: StreamRequest<'_>,
        cancel_rx: Option<&watch::Receiver<bool>>,
        mut on_event: F,
    ) -> Result<StreamingChatResponse, LlmError>
    where
        F: FnMut(StreamEvent) + Send,
    {
        if is_cancelled(cancel_rx) {
            return Err(LlmError::Cancelled);
        }

        // If the caller supplied an explicit external base_url in credentials while our engine has
        // none configured, stream directly to that server URL without mutating global config.
        let cred_base = req.credentials.base_url.trim().trim_end_matches('/');
        if !cred_base.is_empty() && self.config().external_server_url.is_empty() {
            let api_key = (!req.credentials.api_key.trim().is_empty())
                .then(|| req.credentials.api_key.trim().to_string());
            let (vision, n_ctx) = probe_server_props(
                &self.inner.client,
                cred_base,
                api_key.as_deref(),
                &self.inner.logs,
            )
            .await;
            let cfg = self.config();
            let effective_ctx = if n_ctx > 0 { n_ctx } else { cfg.context_tokens };
            let resp = stream_llama_chat_completions(
                &self.inner.client,
                cred_base,
                api_key.as_deref(),
                &cfg,
                vision,
                effective_ctx,
                req.messages,
                req.system_prompt,
                req.tools,
                ThinkingDepth::from_wire(&req.credentials.thinking_effort),
                req.request_timeout,
                cancel_rx,
                &mut on_event,
            )
            .await?;
            if let Some(t) = &resp.timings {
                self.inner.timings_tx.send_replace(Some(t.clone()));
                write_recover(&self.inner.status).last_timings = Some(t.clone());
            }
            return Ok(resp);
        }

        let _active_guard = ActiveRequestGuard::new(&self.inner);
        let _inference_guard = if let Some(rx) = cancel_rx {
            let mut rx_clone = rx.clone();
            if *rx_clone.borrow() {
                return Err(LlmError::Cancelled);
            }
            tokio::select! {
                guard = self.inner.inference_lock.lock() => guard,
                _ = async {
                    while !*rx_clone.borrow() {
                        if rx_clone.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    }
                } => {
                    return Err(LlmError::Cancelled);
                }
            }
        } else {
            self.inner.inference_lock.lock().await
        };
        let model_selector = req.credentials.model_id.trim();
        self.check_selection(model_selector)
            .map_err(|e| LlmError::Generic(e.to_string()))?;

        let cfg = self.config();
        if cfg.external_server_url.is_empty()
            && let Some(resolved) = resolve_local_model_in(
                &cfg.effective_models_dir(),
                &cfg.extra_model_dirs,
                model_selector,
            )
            && resolved.format != LocalModelFormat::Gguf
        {
            // Shut down any running llama-server before delegating to Basalt or SafeTensors so
            // two large local models never compete for VRAM/RAM simultaneously.
            self.shutdown_gguf_only().await;
            return match resolved.format {
                LocalModelFormat::Basalt => {
                    self.inner.safetensors.shutdown().await;
                    *write_recover(&self.inner.active_format) = LocalModelFormat::Basalt;
                    self.inner
                        .basalt
                        .stream_chat(&resolved.file_path, req, cancel_rx, on_event)
                        .await
                }
                LocalModelFormat::SafeTensors => {
                    *write_recover(&self.inner.active_format) = LocalModelFormat::SafeTensors;
                    self.inner
                        .safetensors
                        .stream_chat(
                            &resolved.file_path,
                            Some(&self.inner.basalt),
                            req,
                            cancel_rx,
                            on_event,
                        )
                        .await
                }
                LocalModelFormat::Gguf => unreachable!(),
            };
        }

        for attempt in 0..2 {
            self.ensure_started_locked(model_selector, cancel_rx)
                .await?;
            let (base_url, api_key, vision_enabled, context_window_tokens, owns_process, lease) = {
                let st = self.inner.lifecycle.lock().await;
                (
                    st.base_url.clone().ok_or_else(|| {
                        LlmError::Generic("llama-server is not running".to_string())
                    })?,
                    st.api_key.clone(),
                    st.vision_enabled,
                    st.context_window_tokens,
                    st.owns_process,
                    st.monitor.as_ref().map(|m| m.subscribe()),
                )
            };
            let cfg = self.config();
            let active_model_hint = {
                let st = self.inner.lifecycle.lock().await;
                st.active_model_id
                    .clone()
                    .unwrap_or_else(|| model_selector.to_string())
            };
            let mut emitted_visible = false;
            let stream = stream_llama_chat_completions_with_model_hint(
                &self.inner.client,
                &base_url,
                api_key.as_deref(),
                &cfg,
                Some(active_model_hint.as_str()),
                self.inner.dedicated_voice.load(Ordering::Acquire),
                vision_enabled,
                context_window_tokens,
                req.messages,
                req.system_prompt,
                req.tools,
                ThinkingDepth::from_wire(&req.credentials.thinking_effort),
                req.request_timeout,
                cancel_rx,
                |ev| {
                    if matches!(
                        ev,
                        StreamEvent::Text(_) | StreamEvent::ToolCallDelta { name: Some(_), .. }
                    ) {
                        emitted_visible = true;
                    }
                    on_event(ev);
                },
            );
            let res = runtime_memory::protect(lease, stream).await;

            match res {
                Ok(resp) => {
                    if let Some(t) = &resp.timings {
                        self.inner.timings_tx.send_replace(Some(t.clone()));
                        write_recover(&self.inner.status).last_timings = Some(t.clone());
                    }
                    return Ok(resp);
                }
                Err(LlmError::Connection(msg)) if owns_process => {
                    let was_safe = self.is_cuda_safe_mode();
                    let child_died = {
                        let mut st = self.inner.lifecycle.lock().await;
                        !st.child_is_alive()
                    };
                    if child_died && !was_safe {
                        self.set_cuda_safe_mode(true);
                        self.record_log(
                            LocalEngineLogSource::Lifecycle,
                            "managed llama-server exited unexpectedly (cause unknown); engaging CUDA Safe Mode (GGML_CUDA_DISABLE_GRAPHS=1, headroom >= 2048 MiB, -ub 128)",
                        );
                    }
                    if attempt == 0
                        && !emitted_visible
                        && (child_died || self.inner.active_requests.load(Ordering::SeqCst) <= 1)
                    {
                        warn!(
                            error = %msg,
                            safe_mode = self.is_cuda_safe_mode(),
                            "managed llama-server connection dropped; restarting once"
                        );
                        self.record_log(
                            LocalEngineLogSource::Lifecycle,
                            &format!("server connection lost ({msg}); attempting restart"),
                        );
                        self.shutdown().await;
                        continue;
                    }
                    if child_died {
                        self.shutdown().await;
                        return Err(LlmError::Connection(format!(
                            "Local model server stopped ({msg}). CUDA Safe Mode is active. Check for prior actions before retrying."
                        )));
                    }
                    return Err(LlmError::Connection(msg));
                }
                Err(err) => return Err(err),
            }
        }

        Err(LlmError::Generic(
            "llama-server failed after restart attempt".to_string(),
        ))
    }

    /// Counts prompt tokens using the live server's `/apply-template` + `/tokenize` endpoints.
    pub async fn count_tokens(
        &self,
        messages: &[ChatMessage],
        system_prompt: Option<&str>,
        tools: &[ToolSchema],
    ) -> Option<u64> {
        let _active_guard = ActiveRequestGuard::new(&self.inner);
        let (base_url, api_key, _lease) = {
            let st = self.inner.lifecycle.lock().await;
            (
                st.base_url.clone()?,
                st.api_key.clone(),
                st.monitor.as_ref().map(|m| m.subscribe()),
            )
        };

        let mut plain_messages = Vec::new();
        if let Some(sp) = system_prompt
            && !sp.trim().is_empty()
        {
            plain_messages.push(json!({ "role": "system", "content": sp }));
        }
        let mut image_count = 0u64;
        for m in messages {
            if m.pending {
                continue;
            }
            image_count += m
                .attachments
                .iter()
                .filter(|a| a.mime_type.to_ascii_lowercase().starts_with("image/"))
                .count() as u64;
            let role = match m.role {
                ChatRole::User => "user",
                ChatRole::Assistant => "assistant",
                ChatRole::Tool => "tool",
            };
            plain_messages.push(json!({ "role": role, "content": m.text() }));
        }

        let mut template_body = json!({ "messages": plain_messages });
        if !tools.is_empty() {
            template_body["tools"] = Value::Array(wrap_tool_schemas(tools));
        }

        let mut req1 = self
            .inner
            .client
            .post(format!("{base_url}/apply-template"))
            .timeout(Duration::from_secs(10))
            .json(&template_body);
        if let Some(key) = &api_key {
            req1 = req1.bearer_auth(key);
        }
        let resp1 = req1.send().await.ok()?;
        if !resp1.status().is_success() {
            return None;
        }
        let v1: Value = resp1.json().await.ok()?;
        let prompt = v1.get("prompt")?.as_str()?;

        let mut req2 = self
            .inner
            .client
            .post(format!("{base_url}/tokenize"))
            .timeout(Duration::from_secs(10))
            .json(&json!({ "content": prompt }));
        if let Some(key) = &api_key {
            req2 = req2.bearer_auth(key);
        }
        let resp2 = req2.send().await.ok()?;
        if !resp2.status().is_success() {
            return None;
        }
        let v2: Value = resp2.json().await.ok()?;
        let token_count = v2.get("tokens")?.as_array()?.len() as u64;
        Some(token_count + image_count * LOCAL_IMAGE_TOKENS)
    }
}

struct ActiveRequestGuard<'a> {
    inner: &'a LocalLlamaInner,
}

impl<'a> ActiveRequestGuard<'a> {
    fn new(inner: &'a LocalLlamaInner) -> Self {
        inner.active_requests.fetch_add(1, Ordering::SeqCst);
        inner
            .last_activity_epoch_ms
            .store(Utc::now().timestamp_millis(), Ordering::SeqCst);
        Self { inner }
    }
}

impl Drop for ActiveRequestGuard<'_> {
    fn drop(&mut self) {
        self.inner.active_requests.fetch_sub(1, Ordering::SeqCst);
        self.inner
            .last_activity_epoch_ms
            .store(Utc::now().timestamp_millis(), Ordering::SeqCst);
    }
}

fn spawn_log_drainer<R>(reader: R, inner: Arc<LocalLlamaInner>) -> JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if !line.trim().is_empty() {
                debug!(target: "llama_server", "{line}");
                LocalLlamaEngine::record_log_inner(
                    &inner.logs,
                    LocalEngineLogSource::LlamaServer,
                    &line,
                );
            }
        }
    })
}

async fn terminate_child_and_drainers(
    mut child: Child,
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
    wait_timeout: Duration,
) {
    // Kill the child BEFORE touching pipe readers so the child closes its write-ends and
    // async readers observe clean EOF without any Windows pipe-close deadlock.
    let _ = child.start_kill();
    let _ = tokio::time::timeout(wait_timeout, child.wait()).await;

    for task in [stdout_task, stderr_task].into_iter().flatten() {
        let mut handle = task;
        if tokio::time::timeout(Duration::from_millis(500), &mut handle)
            .await
            .is_err()
        {
            handle.abort();
        }
    }
}

fn is_cancelled(cancel_rx: Option<&watch::Receiver<bool>>) -> bool {
    cancel_rx.is_some_and(|rx| *rx.borrow())
}

async fn wait_for_cancelled(cancel_rx: Option<&watch::Receiver<bool>>) {
    let Some(rx) = cancel_rx else {
        std::future::pending::<()>().await;
        return;
    };
    let mut cloned = rx.clone();
    if *cloned.borrow() {
        return;
    }
    while cloned.changed().await.is_ok() {
        if *cloned.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

async fn check_health_once(client: &Client, server_url: &str, api_key: Option<&str>) -> bool {
    let mut req = client
        .get(format!("{}/health", server_url.trim_end_matches('/')))
        .timeout(DEFAULT_PROBE_TIMEOUT);
    if let Some(key) = api_key
        && !key.is_empty()
    {
        req = req.bearer_auth(key);
    }
    match req.send().await {
        Ok(resp) => resp.status().is_success(),
        Err(_) => false,
    }
}

/// Polls `{server_url}/health` until it returns 2xx, `child` exits early, timeout elapses, or cancelled.
pub async fn wait_for_healthy(
    client: &Client,
    mut child: Option<&mut Child>,
    server_url: &str,
    api_key: Option<&str>,
    timeout: Duration,
    poll_interval: Duration,
    cancel_rx: Option<&watch::Receiver<bool>>,
) -> Result<bool, LocalLlamaError> {
    let deadline = Instant::now() + timeout;
    loop {
        if is_cancelled(cancel_rx) {
            return Err(LocalLlamaError::Cancelled);
        }
        if let Some(proc) = child.as_deref_mut()
            && matches!(proc.try_wait(), Ok(Some(_)))
        {
            return Ok(false);
        }

        let healthy = tokio::select! {
            biased;
            _ = wait_for_cancelled(cancel_rx) => return Err(LocalLlamaError::Cancelled),
            ok = check_health_once(client, server_url, api_key) => ok,
        };
        if healthy {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }

        tokio::select! {
            biased;
            _ = wait_for_cancelled(cancel_rx) => return Err(LocalLlamaError::Cancelled),
            _ = tokio::time::sleep(poll_interval) => {}
        }
    }
}

async fn probe_server_props(
    client: &Client,
    server_url: &str,
    api_key: Option<&str>,
    logs: &StdMutex<VecDeque<LocalEngineLogLine>>,
) -> (bool, u32) {
    let mut req = client
        .get(format!("{}/props", server_url.trim_end_matches('/')))
        .timeout(DEFAULT_PROBE_TIMEOUT);
    if let Some(key) = api_key
        && !key.is_empty()
    {
        req = req.bearer_auth(key);
    }
    let Ok(resp) = req.send().await else {
        return (false, 0);
    };
    if !resp.status().is_success() {
        return (false, 0);
    }
    let Ok(val) = resp.json::<Value>().await else {
        return (false, 0);
    };
    let vision = val
        .get("modalities")
        .and_then(|m| m.get("vision"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let n_ctx = val
        .get("default_generation_settings")
        .and_then(|d| d.get("n_ctx"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let model_name = val
        .get("model_path")
        .and_then(|v| v.as_str())
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
        .unwrap_or("");
    LocalLlamaEngine::record_log_inner(
        logs,
        LocalEngineLogSource::Lifecycle,
        &format!("props: model={model_name} vision={vision} n_ctx={n_ctx}"),
    );
    (vision, n_ctx)
}

async fn find_healthy_matching_server(
    client: &Client,
    model_file: &Path,
    ports: &[u16],
    cancel_rx: Option<&watch::Receiver<bool>>,
) -> Result<Option<String>, LocalLlamaError> {
    let target_name = model_file
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if target_name.is_empty() {
        return Ok(None);
    }
    for &port in ports {
        if is_cancelled(cancel_rx) {
            return Err(LocalLlamaError::Cancelled);
        }
        let candidate_url = format!("http://{LOOPBACK_HOST}:{port}");
        let resp = match client
            .get(format!("{candidate_url}/props"))
            .timeout(DEFAULT_PROBE_TIMEOUT)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            _ => continue,
        };
        let Ok(val) = resp.json::<Value>().await else {
            continue;
        };
        let advertised = val.get("model_path").and_then(|v| v.as_str()).unwrap_or("");
        let advertised_name = advertised
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if advertised_name == target_name && check_health_once(client, &candidate_url, None).await {
            return Ok(Some(candidate_url));
        }
    }
    Ok(None)
}

// -----------------------------------------------------------------------------
// Streaming `/v1/chat/completions` client
// -----------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct LlamaChunkDto {
    #[serde(default)]
    choices: Vec<LlamaChunkChoice>,
    #[serde(default)]
    usage: Option<LlamaUsageDto>,
    #[serde(default)]
    timings: Option<LlamaTimingsDto>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct LlamaChunkChoice {
    #[serde(default)]
    delta: Option<LlamaChunkDelta>,
}

#[derive(Debug, Deserialize)]
struct LlamaChunkDelta {
    #[serde(default)]
    content: Option<Value>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<LlamaChunkToolCall>>,
}

#[derive(Debug, Deserialize)]
struct LlamaChunkToolCall {
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<LlamaChunkFunction>,
}

#[derive(Debug, Deserialize)]
struct LlamaChunkFunction {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct LlamaUsageDto {
    #[serde(default)]
    prompt_tokens: Option<i64>,
    #[serde(default)]
    completion_tokens: Option<i64>,
    #[serde(default)]
    prompt_cache_hit_tokens: Option<i64>,
    #[serde(default)]
    prompt_cache_miss_tokens: Option<i64>,
    #[serde(default)]
    prompt_tokens_details: Option<LlamaPromptTokensDetails>,
}

#[derive(Debug, Deserialize)]
struct LlamaPromptTokensDetails {
    #[serde(default)]
    cached_tokens: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct LlamaTimingsDto {
    #[serde(default)]
    prompt_n: Option<u64>,
    #[serde(default)]
    cache_n: Option<u64>,
    #[serde(default)]
    predicted_n: Option<u64>,
    #[serde(default)]
    predicted_ms: Option<f64>,
    #[serde(default)]
    predicted_per_second: Option<f64>,
    #[serde(default)]
    prompt_per_second: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct LlamaWholeResponseDto {
    #[serde(default)]
    choices: Vec<LlamaWholeChoice>,
    #[serde(default)]
    usage: Option<LlamaUsageDto>,
    #[serde(default)]
    timings: Option<LlamaTimingsDto>,
}

#[derive(Debug, Deserialize)]
struct LlamaWholeChoice {
    #[serde(default)]
    message: Option<LlamaWholeMessage>,
}

#[derive(Debug, Deserialize)]
struct LlamaWholeMessage {
    #[serde(default)]
    content: Option<Value>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<LlamaWholeToolCall>>,
}

#[derive(Debug, Deserialize)]
struct LlamaWholeToolCall {
    #[serde(default)]
    id: String,
    #[serde(default)]
    function: LlamaWholeFunction,
}

#[derive(Debug, Default, Deserialize)]
struct LlamaWholeFunction {
    #[serde(default)]
    name: String,
    #[serde(default)]
    arguments: Value,
}

fn parse_timings_dto(dto: &LlamaTimingsDto, live_n_ctx: u32) -> LocalGenerationTimings {
    let prompt = dto.prompt_n.unwrap_or(0);
    let cache = dto.cache_n.unwrap_or(0);
    let generated = dto.predicted_n.unwrap_or(0);
    let tps = dto.predicted_per_second.unwrap_or(0.0);
    let predicted_ms = dto.predicted_ms.filter(|&ms| ms > 0.0).unwrap_or_else(|| {
        if generated > 0 && tps > 0.0 {
            (generated as f64 / tps) * 1000.0
        } else {
            0.0
        }
    });
    let total_used = prompt.saturating_add(cache).saturating_add(generated);
    let n_ctx = if live_n_ctx > 0 {
        u64::from(live_n_ctx)
    } else {
        total_used
    };
    LocalGenerationTimings {
        prompt_tokens: prompt,
        cache_tokens: cache,
        generated_tokens: generated,
        predicted_ms,
        tokens_per_second: tps,
        prompt_tokens_per_second: dto.prompt_per_second.unwrap_or(0.0),
        context_tokens_used: total_used.min(n_ctx),
        context_window_tokens: n_ctx,
    }
}

fn flexible_content_to_string(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|item| {
                item.get("text")
                    .and_then(|t| t.as_str())
                    .or_else(|| item.as_str())
            })
            .collect::<Vec<_>>()
            .join(""),
        Some(other) => other.to_string(),
    }
}

fn normalize_tool_arguments_value(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.clone()),
        Value::Object(map) => Some(Value::Object(map.clone()).to_string()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn wrap_tool_schemas(tools: &[ToolSchema]) -> Vec<Value> {
    tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                }
            })
        })
        .collect()
}

fn build_local_openai_messages(
    messages: &[ChatMessage],
    system_prompt: Option<&str>,
    vision_enabled: bool,
) -> Vec<OpenAIMessage> {
    let prepped = with_current_time(&cap_for_request(messages, MAX_REQUEST_MESSAGE_CHARS), None);
    let non_pending: Vec<&ChatMessage> = prepped.iter().filter(|m| !m.pending).collect();

    // Keep images only on the newest MAX_IMAGE_MESSAGES turns when the projector is enabled.
    let mut image_turn_indices: Vec<usize> = non_pending
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            m.role == ChatRole::User
                && m.attachments
                    .iter()
                    .any(|a| a.mime_type.to_ascii_lowercase().starts_with("image/"))
        })
        .map(|(i, _)| i)
        .collect();
    if image_turn_indices.len() > MAX_IMAGE_MESSAGES {
        let keep_from = image_turn_indices.len() - MAX_IMAGE_MESSAGES;
        image_turn_indices = image_turn_indices.split_off(keep_from);
    }
    let keep_image_set: HashSet<usize> = image_turn_indices.into_iter().collect();

    let converted: Vec<OpenAIMessage> = non_pending
        .iter()
        .enumerate()
        .map(|(idx, msg)| {
            if msg.role == ChatRole::User {
                let image_count = msg
                    .attachments
                    .iter()
                    .filter(|a| crate::messages::is_raster_image_mime(&a.mime_type))
                    .count();
                if image_count > 0 && (!vision_enabled || !keep_image_set.contains(&idx)) {
                    let split = split_attachments(&msg.attachments);
                    let (doc_text, _) =
                        crate::messages::extract_document_attachments_text(&msg.attachments, true);
                    let mut text = format!(
                        "{}{}{}{}",
                        split.text_prefix,
                        doc_text,
                        unconsumable_note(&msg.attachments),
                        msg.text()
                    );
                    text.push_str(&format!(
                        "\n[{image_count} image(s) attached earlier — no longer in view]"
                    ));
                    return OpenAIMessage {
                        role: "user".to_string(),
                        content: Some(Value::String(text)),
                        tool_calls: None,
                        tool_call_id: None,
                        reasoning_content: None,
                    };
                }
            }
            to_openai_message(
                msg,
                crate::catalog::ReasoningRequestMode::None,
                vision_enabled,
                false,
            )
        })
        .collect();

    let mut out = Vec::with_capacity(converted.len() + 1);
    if let Some(sp) = system_prompt
        && !sp.trim().is_empty()
    {
        out.push(OpenAIMessage {
            role: "system".to_string(),
            content: Some(Value::String(sp.to_string())),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        });
    }
    out.extend(sanitize_tool_messages(&converted, false));
    out
}

/// Thinking-token budget sent to `llama-server` for each depth, or `None` for no cap.
///
/// Local templates disagree on `reasoning_effort` (some raise on values they do not list), so
/// depth is expressed as a per-request `thinking_budget_tokens` cap, which every reasoning
/// template honours: the server closes the thought block once the budget is spent.
pub fn local_thinking_budget(thinking: ThinkingDepth) -> Option<u32> {
    match thinking {
        ThinkingDepth::Low => Some(512),
        ThinkingDepth::Medium => Some(2_048),
        ThinkingDepth::High => Some(8_192),
        ThinkingDepth::Max | ThinkingDepth::Default | ThinkingDepth::Off => None,
    }
}

/// Writes the thinking controls for one local request into `body`.
///
/// Sends BOTH `reasoning_budget` (`0` for off, `-1` for unlimited, `N` for cap) AND
/// `thinking_budget_tokens` alongside `chat_template_kwargs.enable_thinking` so all
/// `llama-server` versions honor thinking budgets.
pub(crate) fn apply_local_thinking(body: &mut Value, thinking: ThinkingDepth) {
    match thinking {
        ThinkingDepth::Default => {}
        ThinkingDepth::Off => {
            body["chat_template_kwargs"] = json!({ "enable_thinking": false });
            body["reasoning_budget"] = json!(0);
            body["thinking_budget_tokens"] = json!(0);
        }
        ThinkingDepth::Max => {
            body["chat_template_kwargs"] = json!({ "enable_thinking": true });
            body["reasoning_budget"] = json!(-1);
        }
        _ => {
            body["chat_template_kwargs"] = json!({ "enable_thinking": true });
            if let Some(budget) = local_thinking_budget(thinking) {
                body["reasoning_budget"] = Value::Number(budget.into());
                body["thinking_budget_tokens"] = Value::Number(budget.into());
            }
        }
    }
}

/// Selects sensible architecture-aware sampling defaults for local GGUF models.
pub(crate) fn sampling_for_local_model(
    model_hint: Option<&str>,
    thinking: ThinkingDepth,
) -> (f64, f64, u32, f64) {
    let name = model_hint.unwrap_or("").to_ascii_lowercase();
    if name.contains("gemma-3")
        || name.contains("gemma3")
        || name.contains("gemma-4")
        || name.contains("gemma4")
    {
        (1.0, 0.95, 64, 0.0)
    } else if (name.contains("qwen3") || name.contains("qwen-3")) && thinking != ThinkingDepth::Off
    {
        (0.6, 0.95, 20, 0.0)
    } else if name.contains("deepseek-r1") || name.contains("deepseek_r1") {
        (0.6, 0.95, 40, 0.05)
    } else if name.contains("devstral") || name.contains("mistral") || name.contains("ministral") {
        (0.2, 0.95, 40, 0.05)
    } else {
        (0.7, 0.9, 40, 0.05)
    }
}

/// Streams a single `/v1/chat/completions` request against a `llama-server` endpoint with full
/// support for answer deltas, reasoning/thinking deltas, OpenAI tool calls, `timings`, and
/// cooperative cancellation.
#[allow(clippy::too_many_arguments)]
pub async fn stream_llama_chat_completions<F>(
    client: &Client,
    base_url: &str,
    api_key: Option<&str>,
    config: &LlamaLaunchConfig,
    vision_enabled: bool,
    context_window_tokens: u32,
    messages: &[ChatMessage],
    system_prompt: Option<&str>,
    tools: &[ToolSchema],
    thinking: ThinkingDepth,
    request_timeout: Option<Duration>,
    cancel_rx: Option<&watch::Receiver<bool>>,
    on_event: F,
) -> Result<StreamingChatResponse, LlmError>
where
    F: FnMut(StreamEvent) + Send,
{
    stream_llama_chat_completions_with_model_hint(
        client,
        base_url,
        api_key,
        config,
        None,
        false,
        vision_enabled,
        context_window_tokens,
        messages,
        system_prompt,
        tools,
        thinking,
        request_timeout,
        cancel_rx,
        on_event,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn stream_llama_chat_completions_with_model_hint<F>(
    client: &Client,
    base_url: &str,
    api_key: Option<&str>,
    config: &LlamaLaunchConfig,
    model_hint: Option<&str>,
    dedicated_voice: bool,
    vision_enabled: bool,
    context_window_tokens: u32,
    messages: &[ChatMessage],
    system_prompt: Option<&str>,
    tools: &[ToolSchema],
    thinking: ThinkingDepth,
    request_timeout: Option<Duration>,
    cancel_rx: Option<&watch::Receiver<bool>>,
    mut on_event: F,
) -> Result<StreamingChatResponse, LlmError>
where
    F: FnMut(StreamEvent) + Send,
{
    if is_cancelled(cancel_rx) {
        return Err(LlmError::Cancelled);
    }

    let wire_messages = build_local_openai_messages(messages, system_prompt, vision_enabled);
    let (temperature, top_p, top_k, min_p) = if dedicated_voice {
        // Small conversational models must copy corrections and file paths
        // faithfully. Chat and agent sampling remain model-specific.
        (0.2, 0.9, 20, 0.0)
    } else {
        sampling_for_local_model(model_hint, thinking)
    };
    let mut body = json!({
        "messages": wire_messages,
        "stream": true,
        "stream_options": { "include_usage": true },
        "cache_prompt": true,
        "temperature": temperature,
        "top_p": top_p,
        "top_k": top_k,
        "min_p": min_p,
    });
    if config.max_output_tokens > 0 {
        body["max_tokens"] = Value::Number(config.max_output_tokens.into());
    }
    apply_local_thinking(&mut body, thinking);
    if !tools.is_empty() {
        body["tools"] = Value::Array(wrap_tool_schemas(tools));
        body["parallel_tool_calls"] = Value::Bool(true);
    }

    let endpoint = format!("{}/v1/chat/completions", base_url.trim_end_matches('/'));
    let mut http_req = client
        .post(&endpoint)
        .header("Accept", "text/event-stream")
        .json(&body);
    if let Some(key) = api_key
        && !key.trim().is_empty()
    {
        http_req = http_req.bearer_auth(key.trim());
    }

    let first_byte_timeout = crate::adapters::effective_first_byte_timeout(true, request_timeout);
    let resp = tokio::select! {
        biased;
        _ = wait_for_cancelled(cancel_rx) => return Err(LlmError::Cancelled),
        res = crate::adapters::send_with_first_byte_timeout(http_req, Some(first_byte_timeout)) => res?,
    };

    let status = resp.status();
    if !status.is_success() {
        let code = status.as_u16();
        let err_body = resp.text().await.unwrap_or_default();
        return Err(LlmError::from_status(code, err_body));
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if !content_type.contains("text/event-stream") {
        let raw = tokio::select! {
            biased;
            _ = wait_for_cancelled(cancel_rx) => return Err(LlmError::Cancelled),
            res = resp.text() => res?,
        };
        return parse_whole_llama_response(&raw, context_window_tokens, &mut on_event);
    }

    let mut accumulator = StreamAccumulator::new();
    let mut think_extractor = crate::stream::ThinkTagExtractor::new();
    let mut byte_stream = resp.bytes_stream();
    let mut buffer: Vec<u8> = Vec::with_capacity(4096);
    let mut decoder = SseDecoder::new();
    let mut saw_frame = false;
    let mut saw_done = false;
    let mut next_tool_index: usize = 0;

    let mut handle_sse_data = |data: &str| -> Result<(), LlmError> {
        let trimmed = data.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if trimmed == "[DONE]" {
            saw_done = true;
            return Ok(());
        }
        let chunk = match serde_json::from_str::<LlamaChunkDto>(trimmed) {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "dropped malformed llama-server SSE chunk");
                return Ok(());
            }
        };
        saw_frame = true;

        if let Some(err_val) = chunk.error {
            let msg = err_val
                .get("message")
                .and_then(|m| m.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| err_val.to_string());
            return Err(LlmError::Generic(msg));
        }

        if let Some(t_dto) = chunk.timings {
            let timings = parse_timings_dto(&t_dto, context_window_tokens);
            let ev = StreamEvent::Timings(timings);
            accumulator.apply(&ev);
            on_event(ev);
        }

        if let Some(u) = chunk.usage {
            let ev = usage_dto_to_event(&u);
            accumulator.apply(&ev);
            on_event(ev);
        }

        if let Some(choice) = chunk.choices.into_iter().next()
            && let Some(delta) = choice.delta
        {
            if let Some(r) = delta
                .reasoning_content
                .or(delta.reasoning)
                .filter(|s| !s.is_empty())
            {
                let ev = StreamEvent::Reasoning(r);
                accumulator.apply(&ev);
                on_event(ev);
            }
            let text = flexible_content_to_string(delta.content.as_ref());
            if !text.is_empty() {
                for ev in think_extractor.push(&text) {
                    accumulator.apply(&ev);
                    on_event(ev);
                }
            }
            if let Some(calls) = delta.tool_calls {
                for tc in calls {
                    let index = tc.index.unwrap_or_else(|| {
                        let i = next_tool_index;
                        next_tool_index += 1;
                        i
                    });
                    if index >= next_tool_index {
                        next_tool_index = index + 1;
                    }
                    let ev = StreamEvent::ToolCallDelta {
                        index,
                        id: tc.id,
                        name: tc.function.as_ref().and_then(|f| f.name.clone()),
                        arguments_delta: tc
                            .function
                            .as_ref()
                            .and_then(|f| normalize_tool_arguments_value(f.arguments.as_ref())),
                        thought_signature: None,
                        responses_reasoning_items: None,
                    };
                    accumulator.apply(&ev);
                    on_event(ev);
                }
            }
        }
        Ok(())
    };

    let chunk_idle_timeout = crate::adapters::DEFAULT_SSE_CHUNK_IDLE_TIMEOUT;
    loop {
        let next_chunk = tokio::select! {
            biased;
            _ = wait_for_cancelled(cancel_rx) => return Err(LlmError::Cancelled),
            res = tokio::time::timeout(chunk_idle_timeout, byte_stream.next()) => {
                match res {
                    Ok(item) => item,
                    Err(_) => {
                        return Err(LlmError::Connection(format!(
                            "Local stream stalled: no data received for {}s",
                            chunk_idle_timeout.as_secs()
                        )));
                    }
                }
            }
        };
        let Some(chunk_res) = next_chunk else {
            break;
        };
        let chunk = chunk_res?;
        buffer.extend_from_slice(&chunk);

        let mut consumed = 0usize;
        while let Some(rel_nl) = buffer[consumed..].iter().position(|&b| b == b'\n') {
            let line_end = consumed + rel_nl;
            let line = String::from_utf8_lossy(&buffer[consumed..line_end]);
            consumed = line_end + 1;
            if let Some(ev) = decoder.feed(&line) {
                handle_sse_data(&ev.data)?;
            }
        }
        if consumed > 0 {
            buffer.drain(..consumed);
        }
    }

    if !buffer.is_empty() {
        let tail = String::from_utf8_lossy(&buffer);
        if let Some(ev) = decoder.feed(&tail) {
            handle_sse_data(&ev.data)?;
        }
    }
    if let Some(ev) = decoder.flush() {
        handle_sse_data(&ev.data)?;
    }
    for tail_ev in think_extractor.finish() {
        accumulator.apply(&tail_ev);
        on_event(tail_ev);
    }

    if !saw_frame && !saw_done && accumulator.is_empty() {
        return Err(LlmError::Connection(
            "llama-server stream produced no frames".to_string(),
        ));
    }

    Ok(accumulator.finish(true, None, None))
}

fn usage_dto_to_event(u: &LlamaUsageDto) -> StreamEvent {
    let hit = u.prompt_cache_hit_tokens.or_else(|| {
        u.prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens)
    });
    let miss = u
        .prompt_cache_miss_tokens
        .or_else(|| hit.and_then(|h| u.prompt_tokens.map(|tot| (tot - h).max(0))));
    StreamEvent::Usage {
        input_tokens: u.prompt_tokens,
        output_tokens: u.completion_tokens,
        cache_hit_tokens: hit,
        cache_miss_tokens: miss,
    }
}

fn parse_whole_llama_response<F>(
    raw: &str,
    context_window_tokens: u32,
    on_event: &mut F,
) -> Result<StreamingChatResponse, LlmError>
where
    F: FnMut(StreamEvent) + Send,
{
    let whole: LlamaWholeResponseDto = serde_json::from_str(raw)
        .map_err(|e| LlmError::Generic(format!("Invalid llama-server response JSON: {e}")))?;

    let timings = whole
        .timings
        .as_ref()
        .map(|t| parse_timings_dto(t, context_window_tokens));
    if let Some(t) = &timings {
        on_event(StreamEvent::Timings(t.clone()));
    }

    let msg = whole.choices.into_iter().next().and_then(|c| c.message);
    let raw_text = flexible_content_to_string(msg.as_ref().and_then(|m| m.content.as_ref()));
    let mut reasoning_buf = msg
        .as_ref()
        .and_then(|m| {
            m.reasoning_content
                .clone()
                .or_else(|| m.reasoning.clone())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();
    let mut text = String::new();
    let mut ex = crate::stream::ThinkTagExtractor::new();
    for ev in ex.push(&raw_text).into_iter().chain(ex.finish()) {
        match ev {
            StreamEvent::Text(t) => text.push_str(&t),
            StreamEvent::Reasoning(r) => reasoning_buf.push_str(&r),
            _ => {}
        }
    }
    let reasoning = (!reasoning_buf.is_empty()).then_some(reasoning_buf);

    if let Some(r) = &reasoning {
        on_event(StreamEvent::Reasoning(r.clone()));
    }
    if !text.is_empty() {
        on_event(StreamEvent::Text(text.clone()));
    }

    let mut calls_map: BTreeMap<usize, ToolCallRecord> = BTreeMap::new();
    if let Some(calls) = msg.and_then(|m| m.tool_calls) {
        for (idx, c) in calls.into_iter().enumerate() {
            let args = normalize_tool_arguments_value(Some(&c.function.arguments))
                .unwrap_or_else(|| "{}".to_string());
            let id = if c.id.is_empty() {
                format!("call_{idx}_{}", c.function.name)
            } else {
                c.id
            };
            calls_map.insert(
                idx,
                ToolCallRecord {
                    id,
                    name: c.function.name,
                    arguments: args,
                    thought_signature: None,
                    responses_reasoning_items: None,
                },
            );
        }
    }

    let usage = if let Some(u) = whole.usage {
        let hit = u
            .prompt_cache_hit_tokens
            .or_else(|| u.prompt_tokens_details.and_then(|d| d.cached_tokens));
        let miss = u
            .prompt_cache_miss_tokens
            .or_else(|| hit.and_then(|h| u.prompt_tokens.map(|tot| (tot - h).max(0))));
        TokenUsage {
            input_tokens: u.prompt_tokens,
            output_tokens: u.completion_tokens,
            cache_hit_tokens: hit,
            cache_miss_tokens: miss,
        }
    } else if let Some(t) = &timings {
        TokenUsage {
            input_tokens: Some((t.prompt_tokens + t.cache_tokens) as i64),
            output_tokens: Some(t.generated_tokens as i64),
            cache_hit_tokens: Some(t.cache_tokens as i64),
            cache_miss_tokens: Some(t.prompt_tokens as i64),
        }
    } else {
        TokenUsage::default()
    };

    Ok(StreamingChatResponse {
        text,
        reasoning,
        tool_calls: calls_map.into_values().collect(),
        usage,
        streamed: false,
        responses_id: None,
        updated_quota: None,
        timings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::AtomicUsize;

    use gestu_storage::models::{ChatMessage, ChatRole, MessagePart, ToolCallRecord};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::catalog::service_by_id;
    use crate::engine::{
        ChatTurnEngine, ProviderCandidate, ToolExecutionOutput, ToolExecutor, TurnEvent, TurnParams,
    };
    use crate::stream::ServiceCredentials;

    #[tokio::test]
    async fn runtime_memory_gguf_reports_advisory_without_killing_child() {
        use crate::runtime_memory::tests::{critical, dummy_child, low};
        let engine = LocalLlamaEngine::new(Client::new(), LlamaLaunchConfig::default());
        let session = Monitor::new(false);
        let notifications = Arc::new(AtomicUsize::new(0));
        let notices = notifications.clone();
        engine.set_memory_callback(Arc::new(move |reason| {
            if reason.is_some() {
                notices.fetch_add(1, Ordering::SeqCst);
            }
        }));
        {
            let mut state = engine.inner.lifecycle.lock().await;
            state.child = Some(dummy_child());
            state.monitor = Some(session.clone());
            state.base_url = Some("http://127.0.0.1:18089".into());
            state.owns_process = true;
            engine.update_status_from_state(&state, LocalEngineState::Ready, None, None);
        }
        LocalLlamaEngine::memory_tick(engine.inner.clone(), session.clone(), low()).await;
        LocalLlamaEngine::memory_tick(engine.inner.clone(), session, critical()).await;
        assert!(engine.inner.lifecycle.lock().await.child_is_alive());
        let status = engine.status_snapshot();
        assert_eq!(status.state, LocalEngineState::Ready);
        assert!(status.memory_status.unwrap().contains("advisory"));
        assert_eq!(notifications.load(Ordering::SeqCst), 0);
        assert!(!engine.is_cuda_safe_mode());
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn runtime_memory_monitor_detaches_when_the_runner_exits() {
        use crate::runtime_memory::tests::dummy_child;
        let engine = LocalLlamaEngine::new(Client::new(), LlamaLaunchConfig::default());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        engine.set_memory_callback(Arc::new(move |message| {
            let _ = tx.send(message);
        }));
        let mut child = dummy_child();
        child.kill().await.unwrap();
        {
            let mut state = engine.inner.lifecycle.lock().await;
            state.child = Some(child);
            state.owns_process = true;
            state.monitor = Some(Monitor::spawn(
                &engine.inner,
                false,
                LocalLlamaEngine::memory_tick,
            ));
        }
        let event = tokio::time::timeout(Duration::from_secs(8), rx.recv())
            .await
            .unwrap();
        assert_eq!(
            event,
            Some(None),
            "ordinary exit must not send a pressure warning"
        );
        assert!(engine.inner.lifecycle.lock().await.monitor.is_none());
        assert_eq!(engine.status_snapshot().state, LocalEngineState::Error);
    }

    // Optional desktop smoke test. Only explicitly supplied local files are considered.
    #[ignore = "requires an explicitly selected GGUF and compatible CPU runner"]
    #[tokio::test]
    async fn desktop_gguf_smoke() {
        let file = PathBuf::from(std::env::var_os("GESTU_SMOKE_GGUF").unwrap());
        let exe = std::env::var("GESTU_SMOKE_RUNNER").unwrap();
        assert!(file.is_file() && Path::new(&exe).is_file());
        let cfg = LlamaLaunchConfig {
            gpu_layers: 0,
            threads: 2,
            context_tokens: 2048,
            ram_cache_mb: 0,
            cache_reuse_tokens: 0,
            cpu_fallback: false,
            reuse_existing_server: false,
            vision_projector_enabled: false,
            server_executable_path: exe,
            models_dir: Some(file.parent().unwrap().to_owned()),
            ..Default::default()
        };
        let client = Client::builder().no_proxy().build().unwrap();
        let engine = LocalLlamaEngine::new(client.clone(), cfg);
        let report = engine.check_fit(file.clone()).await.unwrap();
        println!("{report}");
        if std::env::var("GESTU_SMOKE_GENERATE").as_deref() != Ok("1") {
            return;
        }
        assert!(gestu_model_fit::hardware::ram_memory().unwrap().free >= 15 * 1024);
        let start = std::time::Instant::now();
        let snapshot = engine
            .ensure_started(file.to_str().unwrap(), None)
            .await
            .unwrap();
        let load = start.elapsed();
        let (key, lease) = {
            let st = engine.inner.lifecycle.lock().await;
            assert!(st.owns_process);
            (
                st.api_key.clone().unwrap(),
                st.monitor.as_ref().unwrap().subscribe(),
            )
        };
        let url = snapshot.active_server_url.unwrap();
        let result = client.post(format!("{url}/completion")).bearer_auth(key)
            .timeout(Duration::from_secs(50))
            .json(&json!({"prompt":"The capital of France is","temperature":0.0,"n_predict":8,"stream":false}))
            .send().await;
        let body = match result {
            Ok(r) => r.json::<Value>().await,
            Err(err) => Err(err),
        };
        drop(lease);
        engine.shutdown().await;
        let response = body.unwrap();
        println!(
            "Load {load:?}, timings {}, output {:?}",
            response["timings"], response["content"]
        );
        assert!(
            response["content"]
                .as_str()
                .unwrap_or_default()
                .to_lowercase()
                .contains("paris")
        );
        assert_eq!(
            engine.status_snapshot().state,
            LocalEngineState::Uninitialized
        );
    }

    fn temp_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bundled_cpu_marker_applies_only_to_that_runner_directory() {
        let dir = temp_dir("cpu-marker");
        let exe = dir.join("llama-server.exe");
        assert!(!is_bundled_cpu_runner(&exe));
        std::fs::write(dir.join("gestu-cpu-only.txt"), "cpu").unwrap();
        assert!(is_bundled_cpu_runner(&exe));
        assert!(!is_bundled_cpu_runner(
            &dir.join("custom").join("llama-server.exe")
        ));

        // A GPU-capable runner in a lower-priority directory beats a bundled CPU-only runner.
        let gpu_dir = dir.join("gpu");
        std::fs::create_dir_all(&gpu_dir).unwrap();
        let gpu_exe = gpu_dir.join("llama-server.exe");
        std::fs::write(&gpu_exe, b"gpu-stub").unwrap();
        std::fs::write(&exe, b"cpu-stub").unwrap();
        let found = find_llama_server_executable(None, None, &[dir.clone(), gpu_dir.clone()]);
        assert_eq!(found, Some(gpu_exe));

        // Architecture-aware sampling defaults adapt cleanly across model families.
        assert_eq!(
            sampling_for_local_model(Some("gemma-4-26b-a4b.gguf"), ThinkingDepth::Default),
            (1.0, 0.95, 64, 0.0)
        );
        assert_eq!(
            sampling_for_local_model(Some("Qwen3-30B-A3B.gguf"), ThinkingDepth::High),
            (0.6, 0.95, 20, 0.0)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bonsai_version_uses_only_the_runner_build_number() {
        assert_eq!(
            llama_build("CUDA 13.0\nversion: 10743 (abc)\n"),
            Some(10743)
        );
        assert_eq!(llama_build("version: b11556 (abc)"), Some(11556));
        assert_eq!(
            llama_build("version: 0.6.0-dev (build 11556, commit a9d27ac69)"),
            Some(11556)
        );
        assert_eq!(
            llama_build("version: 1.1.1-dev (build 13334, commit f294bd888)"),
            Some(13334)
        );
        assert_eq!(llama_build("CUDA 13010"), None);

        let qwen4_model = PathBuf::from(r"models\Qwen4-example-Q4_K_M.gguf");
        assert!(check_runner_build_advisory(Some(10743), &qwen4_model).is_err());
        assert!(check_runner_build_advisory(Some(11556), &qwen4_model).is_err());
        assert!(check_runner_build_advisory(Some(13334), &qwen4_model).is_ok());

        let sample_err = "0.00.319.435 E llama_model_load: error loading model: unknown model architecture: 'qwen4exp' | failed";
        assert_eq!(
            extract_unknown_model_architecture(sample_err).as_deref(),
            Some("qwen4exp")
        );
        assert_eq!(
            extract_unknown_model_architecture("unrelated failure"),
            None
        );
    }

    #[test]
    fn launch_args_gpu_defaults_and_redaction() {
        let cfg = LlamaLaunchConfig::default();
        let model = PathBuf::from(r"C:\models\qwen3-8b-Q4_K_M.gguf");
        let args = cfg.build_launch_args(
            &model,
            None,
            8089,
            DEFAULT_GPU_LAYERS,
            Some("secret-token-123"),
            true,
        );

        assert!(
            args.windows(2)
                .any(|w| w == ["-m", r"C:\models\qwen3-8b-Q4_K_M.gguf"])
        );
        assert!(args.windows(2).any(|w| w == ["--host", "127.0.0.1"]));
        assert!(args.windows(2).any(|w| w == ["--port", "8089"]));
        assert!(args.windows(2).any(|w| w == ["-c", "32768"]));
        assert!(args.windows(2).any(|w| w == ["-fit", "on"]));
        assert!(args.windows(2).any(|w| w == ["-fitt", "1536"]));
        assert!(!args.iter().any(|a| a == "-ngl"));
        assert!(args.iter().any(|a| a == "--jinja"));
        assert!(args.windows(2).any(|w| w == ["--reasoning-format", "auto"]));
        assert!(args.windows(2).any(|w| w == ["-np", "1"]));
        assert!(args.windows(2).any(|w| w == ["-ub", "512"]));
        assert!(args.iter().any(|a| a == "--no-webui"));
        assert!(
            args.windows(2)
                .any(|w| w == ["--api-key", "secret-token-123"])
        );
        assert!(args.windows(2).any(|w| w == ["-fa", "on"]));
        assert!(args.windows(2).any(|w| w == ["-ctk", "q8_0"]));
        assert!(args.windows(2).any(|w| w == ["-ctv", "q8_0"]));
        assert!(args.windows(2).any(|w| w == ["--cache-reuse", "256"]));
        assert!(!args.iter().any(|a| a == "-t"));

        // Hybrid MoE expert offload (`-cmoe` / `-ncmoe N`) uses explicit `-ngl` + auto CPU threads.
        let moe_cfg = LlamaLaunchConfig {
            moe_cpu_layers: 16,
            ..Default::default()
        };
        let moe_args =
            moe_cfg.build_launch_args(&model, None, 8092, DEFAULT_GPU_LAYERS, None, true);
        assert!(moe_args.windows(2).any(|w| w == ["-ngl", "99"]));
        assert!(moe_args.windows(2).any(|w| w == ["-ncmoe", "16"]));
        assert!(!moe_args.iter().any(|a| a == "-fit"));
        assert!(moe_args.iter().any(|a| a == "-t"));

        let all_moe_cfg = LlamaLaunchConfig {
            moe_cpu_layers: -1,
            ..Default::default()
        };
        let all_moe_args =
            all_moe_cfg.build_launch_args(&model, None, 8093, DEFAULT_GPU_LAYERS, None, true);
        assert!(all_moe_args.iter().any(|a| a == "-cmoe"));

        let redacted = redact_launch_args(&args);
        assert!(
            redacted
                .windows(2)
                .any(|w| w == ["--api-key", "<redacted>"])
        );
        assert!(!redacted.iter().any(|a| a.contains("secret-token-123")));
        assert!(args.windows(2).any(|w| w == ["--cache-ram", "8192"]));
        assert!(!args.iter().any(|a| a == "-nkvo"));

        // KV cache in RAM (-nkvo) uses explicit -ngl instead of -fit so 128k KV allocates in RAM cleanly.
        let ram_kv_cfg = LlamaLaunchConfig {
            context_tokens: 131_072,
            kv_cache_in_ram: true,
            ram_cache_mb: 12_288,
            ..Default::default()
        };
        let ram_kv_args =
            ram_kv_cfg.build_launch_args(&model, None, 8091, DEFAULT_GPU_LAYERS, None, true);
        assert!(ram_kv_args.windows(2).any(|w| w == ["-c", "131072"]));
        assert!(ram_kv_args.windows(2).any(|w| w == ["-ngl", "99"]));
        assert!(!ram_kv_args.iter().any(|a| a == "-fit"));
        assert!(ram_kv_args.iter().any(|a| a == "-nkvo"));
        assert!(
            ram_kv_args
                .windows(2)
                .any(|w| w == ["--cache-ram", "12288"])
        );

        // Qwen4 GGUF enables 3-tier lazy NVMe PLE (`--lazy-mode auto --load-mode none`),
        // preserves native `-fit on`, and auto-tunes physical CPU decode threads (`-t`/`-tb`).
        let qwen4_model = PathBuf::from(r"models\Qwen4-example-Q4_K_M.gguf");
        let qwen4_args =
            cfg.build_launch_args(&qwen4_model, None, 8094, DEFAULT_GPU_LAYERS, None, true);
        assert!(qwen4_args.windows(2).any(|w| w == ["-fit", "on"]));
        assert!(!qwen4_args.iter().any(|a| a == "-ngl"));
        assert!(qwen4_args.windows(2).any(|w| w == ["--lazy-mode", "auto"]));
        assert!(qwen4_args.windows(2).any(|w| w == ["--load-mode", "none"]));
        assert!(qwen4_args.iter().any(|a| a == "-t"));
        assert!(qwen4_args.iter().any(|a| a == "-tb"));

        // Office LAN Hub binds 0.0.0.0 with persistent Bearer key, and redacts the key cleanly.
        let lan_cfg = LlamaLaunchConfig {
            share_on_lan: true,
            lan_api_key: "gestu-lan-testtoken".into(),
            ..Default::default()
        };
        let lan_args = lan_cfg.build_launch_args(
            &model,
            None,
            8089,
            DEFAULT_GPU_LAYERS,
            Some("gestu-lan-testtoken"),
            true,
        );
        assert!(lan_args.windows(2).any(|w| w == ["--host", "0.0.0.0"]));
        assert!(
            lan_args
                .windows(2)
                .any(|w| w == ["--api-key", "gestu-lan-testtoken"])
        );
        let lan_redacted = redact_launch_args(&lan_args);
        assert!(
            !lan_redacted
                .iter()
                .any(|a| a.contains("gestu-lan-testtoken"))
        );

        // Runtime release asset selection picks the right Windows x64 zips for CUDA, Vulkan, CPU.
        let fake_assets = vec![
            (
                "llama-b13269-bin-win-cuda-12.4-x64.zip".into(),
                "https://ex/cuda.zip".into(),
            ),
            (
                "cudart-llama-bin-win-cuda-12.4-x64.zip".into(),
                "https://ex/cudart.zip".into(),
            ),
            (
                "llama-b13269-bin-win-vulkan-x64.zip".into(),
                "https://ex/vulkan.zip".into(),
            ),
            (
                "llama-b13269-bin-win-cpu-x64.zip".into(),
                "https://ex/cpu.zip".into(),
            ),
        ];
        let cuda_zips =
            select_llama_release_asset_urls(&fake_assets, LlamaRuntimeBackend::Cuda124).unwrap();
        assert_eq!(cuda_zips.len(), 2);
        let vk_zips =
            select_llama_release_asset_urls(&fake_assets, LlamaRuntimeBackend::Vulkan).unwrap();
        assert_eq!(vk_zips.len(), 1);
        assert!(vk_zips[0].0.contains("vulkan"));
        let cpu_zips =
            select_llama_release_asset_urls(&fake_assets, LlamaRuntimeBackend::Cpu).unwrap();
        assert_eq!(cpu_zips.len(), 1);
        assert!(cpu_zips[0].0.contains("cpu"));

        // GitHub `/releases` scan skips drafts and tag-only releases like `v1.1.1` (nightly-tag.txt only)
        // and selects the newest prerelease build (`b13334`) carrying Windows binaries.
        let fake_releases = vec![
            json!({
                "tag_name": "b99999",
                "draft": true,
                "prerelease": true,
                "assets": [
                    { "name": "llama-b99999-bin-win-cuda-12.4-x64.zip", "browser_download_url": "https://ex/draft.zip" }
                ]
            }),
            json!({
                "tag_name": "v1.1.1",
                "draft": false,
                "prerelease": false,
                "assets": [
                    { "name": "nightly-tag.txt", "browser_download_url": "https://ex/nightly-tag.txt" }
                ]
            }),
            json!({
                "tag_name": "b13334",
                "draft": false,
                "prerelease": true,
                "assets": [
                    { "name": "llama-b13334-bin-win-cuda-12.4-x64.zip", "browser_download_url": "https://ex/b13334-cuda.zip" },
                    { "name": "cudart-llama-bin-win-cuda-12.4-x64.zip", "browser_download_url": "https://ex/b13334-cudart.zip" },
                    { "name": "llama-b13334-bin-win-vulkan-x64.zip", "browser_download_url": "https://ex/b13334-vk.zip" },
                    { "name": "llama-b13334-bin-win-cpu-x64.zip", "browser_download_url": "https://ex/b13334-cpu.zip" }
                ]
            }),
        ];
        let (tag, picked) =
            select_latest_llama_release_for_backend(&fake_releases, LlamaRuntimeBackend::Cuda124)
                .unwrap();
        assert_eq!(tag, "b13334");
        assert_eq!(picked.len(), 2);
        assert!(picked[0].0.contains("b13334-bin-win-cuda-12.4-x64.zip"));
    }

    #[test]
    fn launch_args_cpu_override_kv_quant_and_baseline_fallback() {
        let model = PathBuf::from(r"C:\models\model.gguf");
        let mmproj = PathBuf::from(r"C:\models\mmproj-BF16.gguf");

        // CPU mode retains flash attention and KV cache quantization to cut RAM and bandwidth,
        // and includes explicit threads.
        let cpu_cfg = LlamaLaunchConfig {
            context_tokens: 8_192,
            gpu_layers: 0,
            threads: 8,
            flash_attention: true,
            kv_cache_quant: KvCacheQuant::Q8_0,
            ..Default::default()
        };
        let cpu_args = cpu_cfg.build_launch_args(&model, Some(&mmproj), 8090, 0, None, true);
        assert!(cpu_args.windows(2).any(|w| w == ["-ngl", "0"]));
        assert!(!cpu_args.iter().any(|a| a == "-fit"));
        assert!(cpu_args.windows(2).any(|w| w == ["-fa", "on"]));
        assert!(cpu_args.windows(2).any(|w| w == ["-ctk", "q8_0"]));
        assert!(cpu_args.windows(2).any(|w| w == ["-ctv", "q8_0"]));
        assert!(cpu_args.windows(2).any(|w| w == ["-t", "8"]));
        assert!(
            cpu_args
                .windows(2)
                .any(|w| w == ["--mmproj", r"C:\models\mmproj-BF16.gguf"])
        );
        assert!(cpu_args.iter().any(|a| a == "--no-mmproj-offload"));

        // Quantized KV (Q4_0) forces `-fa on` even when `flash_attention` is false, and extra_args
        // override `-ub`.
        let q4_cfg = LlamaLaunchConfig {
            gpu_layers: 24,
            flash_attention: false,
            kv_cache_quant: KvCacheQuant::Q4_0,
            extra_args: vec!["-ub".into(), "512".into()],
            ..Default::default()
        };
        let q4_args = q4_cfg.build_launch_args(&model, None, 8091, 24, None, true);
        assert!(q4_args.windows(2).any(|w| w == ["-ngl", "24"]));
        assert!(q4_args.windows(2).any(|w| w == ["-fa", "on"]));
        assert!(q4_args.windows(2).any(|w| w == ["-ctk", "q4_0"]));
        assert!(q4_args.windows(2).any(|w| w == ["-ctv", "q4_0"]));
        assert!(!q4_args.windows(2).any(|w| w == ["-ub", "256"]));
        assert!(q4_args.windows(2).any(|w| w == ["-ub", "512"]));

        // Baseline fallback (older llama-server) strips optional flags and uses `-ngl`.
        let base_args = LlamaLaunchConfig::default().build_launch_args(
            &model,
            None,
            8092,
            99,
            Some("k"),
            false,
        );
        assert!(base_args.windows(2).any(|w| w == ["-ngl", "99"]));
        assert!(!base_args.iter().any(|a| a == "-fit"));
        assert!(!base_args.iter().any(|a| a == "--no-webui"));
        assert!(!base_args.iter().any(|a| a == "--api-key"));
        assert!(!base_args.iter().any(|a| a == "-fa"));
        assert!(!base_args.iter().any(|a| a == "-ctk"));
        assert!(!base_args.iter().any(|a| a == "--cache-reuse"));

        // Normalization clamps out-of-range inputs cleanly.
        let weird = LlamaLaunchConfig {
            context_tokens: 10,
            gpu_layers: -5,
            threads: 999,
            vram_headroom_mb: 999_999,
            external_server_url: "  http://127.0.0.1:8080/  ".into(),
            ..Default::default()
        }
        .normalized();
        assert_eq!(weird.context_tokens, MIN_CONTEXT_TOKENS);
        assert_eq!(weird.gpu_layers, DEFAULT_GPU_LAYERS);
        assert_eq!(weird.threads, MAX_THREADS);
        assert_eq!(weird.vram_headroom_mb, MAX_VRAM_HEADROOM_MB);
        assert_eq!(weird.external_server_url, "http://127.0.0.1:8080");

        let ctx_128k_cap = LlamaLaunchConfig {
            context_tokens: 262_144,
            kv_cache_in_ram: true,
            ..Default::default()
        }
        .normalized();
        assert_eq!(ctx_128k_cap.context_tokens, MAX_CONTEXT_TOKENS);
        assert!(!ctx_128k_cap.auto_context);
    }

    #[test]
    fn gguf_discovery_import_delete_and_exe_lookup() {
        let root = temp_dir("gestu-gguf-test");
        let models_dir = root.join("models");
        let src_dir = root.join("downloads");
        std::fs::create_dir_all(&models_dir).unwrap();
        std::fs::create_dir_all(&src_dir).unwrap();

        // Put a model and a sibling mmproj projector in the source directory.
        let src_model = src_dir.join("Qwen3-8B-Q4_K_M.gguf");
        let src_mmproj = src_dir.join("mmproj-Qwen3-BF16.gguf");
        std::fs::write(&src_model, vec![0u8; 4096]).unwrap();
        std::fs::write(&src_mmproj, vec![0u8; 1024]).unwrap();

        // Also put a model directly in models_dir and a hidden file that must be ignored.
        std::fs::write(models_dir.join("Gemma-4-IQ4_XS.gguf"), vec![0u8; 2048]).unwrap();
        std::fs::write(models_dir.join(".partial.gguf"), vec![0u8; 128]).unwrap();
        std::fs::write(models_dir.join("notes.txt"), b"ignore").unwrap();

        // Import rejects non-gguf, mmproj, and undersized files.
        let bad_ext = src_dir.join("bad.bin");
        std::fs::write(&bad_ext, vec![0u8; 4096]).unwrap();
        assert!(import_gguf_model_with_min_bytes(&bad_ext, &models_dir, 1024).is_err());
        assert!(import_gguf_model_with_min_bytes(&src_mmproj, &models_dir, 100).is_err());
        assert!(import_gguf_model_with_min_bytes(&src_model, &models_dir, 10_000).is_err());

        // Valid import succeeds, writes .source sidecar, and pairs mmproj from source dir.
        let imported1 = import_gguf_model_with_min_bytes(&src_model, &models_dir, 1024).unwrap();
        assert_eq!(imported1.id, "custom-Qwen3-8B-Q4_K_M");
        assert_eq!(imported1.quantization.as_deref(), Some("Q4_K_M"));
        assert_eq!(imported1.mmproj_path.as_deref(), Some(src_mmproj.as_path()));

        // Second import with same filename collides cleanly to `_2.gguf`.
        let imported2 = import_gguf_model_with_min_bytes(&src_model, &models_dir, 1024).unwrap();
        assert_eq!(imported2.file_name, "Qwen3-8B-Q4_K_M_2.gguf");

        // Discovery finds root + imports models, skips mmproj / dotfiles / txt.
        let discovered = discover_gguf_models(&models_dir);
        assert_eq!(discovered.len(), 3);
        assert!(discovered.iter().any(
            |m| m.id == "custom-Gemma-4-IQ4_XS" && m.quantization.as_deref() == Some("IQ4_XS")
        ));
        assert!(discovered.iter().any(|m| m.id == "custom-Qwen3-8B-Q4_K_M"));
        assert!(
            discovered
                .iter()
                .any(|m| m.id == "custom-Qwen3-8B-Q4_K_M_2")
        );

        // Resolution by id and filename works.
        assert_eq!(
            resolve_model_path(&models_dir, "custom-Qwen3-8B-Q4_K_M"),
            Some(imported1.file_path.clone())
        );

        // Delete removes file and .source sidecar.
        assert!(delete_local_model(&models_dir, &imported1.id).unwrap());
        assert!(!imported1.file_path.exists());
        assert!(!delete_local_model(&models_dir, "non-existent").unwrap());
        assert_eq!(discover_gguf_models(&models_dir).len(), 2);

        // Executable discovery finds llama/llama-server.exe inside a search dir.
        let fake_app = root.join("app_bundle");
        let fake_llama_dir = fake_app.join("llama");
        std::fs::create_dir_all(&fake_llama_dir).unwrap();
        let fake_exe = fake_llama_dir.join(executable_names()[0]);
        std::fs::write(&fake_exe, b"stub").unwrap();
        assert_eq!(
            find_llama_server_executable(Some(fake_app.to_str().unwrap()), None, &[]),
            Some(fake_exe.clone())
        );
        assert_eq!(
            find_llama_server_executable(None, None, &[fake_app]),
            Some(fake_exe)
        );

        assert_eq!(
            strip_think_blocks("<think>hidden</think>\nFinal answer"),
            "Final answer"
        );
        assert_eq!(
            strip_think_blocks("prefix <think>unclosed"),
            "prefix <think>unclosed"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn log_ring_buffer_is_bounded() {
        let engine = LocalLlamaEngine::new(Client::new(), LlamaLaunchConfig::default());
        for i in 0..(LOG_BUFFER_LINES + 50) {
            engine.record_log(LocalEngineLogSource::LlamaServer, &format!("line-{i}"));
        }
        let all = engine.snapshot_logs(0);
        assert_eq!(all.len(), LOG_BUFFER_LINES);
        assert_eq!(all.first().unwrap().text, "line-50");
        assert_eq!(
            all.last().unwrap().text,
            format!("line-{}", LOG_BUFFER_LINES + 49)
        );
        assert_eq!(engine.snapshot_logs(10).len(), 10);
    }

    struct EchoToolExecutor(AtomicUsize);

    impl ToolExecutor for EchoToolExecutor {
        fn tool_schemas(&self) -> Vec<ToolSchema> {
            vec![ToolSchema {
                name: "get_weather".into(),
                description: "Returns weather".into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } }
                }),
            }]
        }

        fn is_write_tool(&self, _name: &str) -> bool {
            false
        }

        fn execute_tool<'a>(
            &'a self,
            call: &'a ToolCallRecord,
        ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>> {
            Box::pin(async move {
                self.0.fetch_add(1, Ordering::SeqCst);
                ToolExecutionOutput {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    content: r#"{"temp_c":21,"condition":"sunny"}"#.to_string(),
                    succeeded: true,
                    duration_ms: 3,
                }
            })
        }
    }

    #[tokio::test]
    async fn mock_health_props_sse_streaming_tool_calls_and_timings() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let health_calls = Arc::new(AtomicUsize::new(0));
        let chat_calls = Arc::new(AtomicUsize::new(0));
        let hc = health_calls.clone();
        let cc = chat_calls.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 16384];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");

                let response = if first_line.starts_with("GET /health ") {
                    let count = hc.fetch_add(1, Ordering::SeqCst);
                    if count == 0 {
                        "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: 26\r\n\r\n{\"status\":\"loading model\"}".to_string()
                    } else {
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 15\r\n\r\n{\"status\":\"ok\"}".to_string()
                    }
                } else if first_line.starts_with("GET /props ") {
                    let body = r#"{"modalities":{"vision":true},"default_generation_settings":{"n_ctx":16384},"model_path":"C:\\models\\qwen3-8b-Q4_K_M.gguf"}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                } else if first_line.starts_with("POST /v1/chat/completions ") {
                    let round = cc.fetch_add(1, Ordering::SeqCst);
                    if round == 0 {
                        // Round 1: reasoning delta + chunked tool call + timings.
                        concat!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
                            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Checking weather\"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_w1\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\"}}]}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"Toronto\\\"}\"}}]}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{}}],\"timings\":{\"prompt_n\":100,\"cache_n\":20,\"predicted_n\":15,\"predicted_per_second\":52.5,\"prompt_per_second\":420.0}}\n\n",
                            "data: [DONE]\n\n"
                        )
                        .to_string()
                    } else {
                        // Round 2: streamed answer deltas + timings.
                        concat!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
                            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Got result\"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"content\":\"It is 21C \"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"content\":\"and sunny.\"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{}}],\"timings\":{\"prompt_n\":40,\"cache_n\":115,\"predicted_n\":8,\"predicted_per_second\":64.0,\"prompt_per_second\":500.0}}\n\n",
                            "data: [DONE]\n\n"
                        )
                        .to_string()
                    }
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_string()
                };

                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let cfg = LlamaLaunchConfig {
            external_server_url: format!("http://{addr}"),
            ..Default::default()
        };
        let local = Arc::new(
            LocalLlamaEngine::new(Client::new(), cfg).with_health_timeouts(
                Duration::from_secs(5),
                Duration::from_secs(5),
                Duration::from_millis(20),
            ),
        );

        let turn_engine = ChatTurnEngine::new(Client::new(), None).with_local_llama(local.clone());
        let exec = EchoToolExecutor(AtomicUsize::new(0));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

        let user_msg = ChatMessage {
            id: "u1".into(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text("Weather in Toronto?".into())],
            attachments: vec![],
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 1_700_000_000_000,
            stat: None,
            created_files: vec![],
        };

        let history = turn_engine
            .run_turn(
                TurnParams {
                    candidates: vec![ProviderCandidate {
                        instance_id: "local-1".into(),
                        service: service_by_id("litert"),
                        credentials: ServiceCredentials {
                            model_id: "custom-qwen3-8b".into(),
                            ..Default::default()
                        },
                        fallback_display_name: None,
                    }],
                    history: vec![user_msg],
                    system_prompt: Some("Be helpful.".into()),
                    request_timeout: Some(Duration::from_secs(10)),
                    allow_tools: true,
                },
                Some(&exec),
                Some(&tx),
                None,
            )
            .await
            .unwrap();

        // /health polled twice (503 -> 200), tool executed once, final answer assembled.
        assert!(health_calls.load(Ordering::SeqCst) >= 2);
        assert_eq!(exec.0.load(Ordering::SeqCst), 1);

        let last_msg = history.last().unwrap();
        assert_eq!(last_msg.text(), "It is 21C and sunny.");
        assert_eq!(last_msg.reasoning().as_deref(), Some("Got result"));
        let stat = last_msg.stat.as_ref().expect("response stat recorded");
        assert_eq!(stat.input_tokens, 155); // prompt_n(40) + cache_n(115)
        assert_eq!(stat.output_tokens, 8);

        let status = local.status_snapshot();
        assert_eq!(status.state, LocalEngineState::Ready);
        assert!(status.vision_enabled);
        assert_eq!(status.context_window_tokens, 16_384);

        let timings = local.last_timings().expect("timings captured");
        assert_eq!(timings.prompt_tokens, 40);
        assert_eq!(timings.cache_tokens, 115);
        assert_eq!(timings.generated_tokens, 8);
        assert!((timings.tokens_per_second - 64.0).abs() < 0.01);
        assert_eq!(timings.context_window_tokens, 16_384);
        assert_eq!(timings.context_tokens_used, 163);

        let mut streamed_text = String::new();
        let mut saw_completed = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                TurnEvent::TextDelta(t) => streamed_text.push_str(&t),
                TurnEvent::Completed { .. } => saw_completed = true,
                _ => {}
            }
        }
        assert_eq!(streamed_text, "It is 21C and sunny.");
        assert!(saw_completed);
    }

    #[tokio::test]
    async fn cancellation_aborts_health_poll_and_mid_stream_sse() {
        // 1. Mid-stream SSE cancellation.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(
                    concat!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n"
                    )
                    .as_bytes(),
                )
                .await;
            let _ = stream.flush().await;
            // Hold open until client cancels and closes socket.
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let cancel_trigger = cancel_tx.clone();
        let mut received = String::new();
        let client = Client::new();
        let cfg = LlamaLaunchConfig::default();

        let err = stream_llama_chat_completions(
            &client,
            &format!("http://{addr}"),
            None,
            &cfg,
            false,
            4096,
            &[],
            None,
            &[],
            ThinkingDepth::Default,
            None,
            Some(&cancel_rx),
            |ev| {
                if let StreamEvent::Text(t) = ev {
                    received.push_str(&t);
                    let _ = cancel_trigger.send(true);
                }
            },
        )
        .await
        .unwrap_err();

        assert_eq!(received, "Hello");
        assert!(matches!(err, LlmError::Cancelled));

        // 2. Health polling cancellation when server stays 503.
        let health_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let health_addr = health_listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = health_listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 2\r\n\r\n{}")
                    .await;
            }
        });

        let (h_cancel_tx, h_cancel_rx) = watch::channel(false);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let _ = h_cancel_tx.send(true);
        });

        let health_err = wait_for_healthy(
            &client,
            None,
            &format!("http://{health_addr}"),
            None,
            Duration::from_secs(10),
            Duration::from_millis(25),
            Some(&h_cancel_rx),
        )
        .await
        .unwrap_err();
        assert!(matches!(health_err, LocalLlamaError::Cancelled));
    }

    #[test]
    fn context_overflow_error_classification() {
        let overflow = LocalLlamaError::Http {
            status: 400,
            body: r#"{"error":{"message":"request exceeds the available context size"}}"#.into(),
        };
        assert!(overflow.is_context_overflow());

        let other = LocalLlamaError::Http {
            status: 500,
            body: "internal error".into(),
        };
        assert!(!other.is_context_overflow());
    }

    #[tokio::test]
    async fn adapter_on_device_handles_whole_body_json_and_missing_engine_error() {
        // Without a LocalLlamaEngine handle or external base_url, OnDevice fails cleanly.
        let client = Client::new();
        let err = crate::adapters::stream_chat(
            &client,
            StreamRequest {
                service: &service_by_id("litert"),
                credentials: &ServiceCredentials::default(),
                messages: &[],
                system_prompt: None,
                tools: &[],
                previous_response_id: None,
                request_timeout: None,
            },
            None,
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("LocalLlamaEngine"));

        // With an explicit external base_url, OnDevice handles non-streaming JSON + timings.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let body = r#"{"choices":[{"message":{"content":"Whole answer","reasoning_content":"Step 1"}}],"timings":{"prompt_n":12,"cache_n":3,"predicted_n":5,"predicted_per_second":42.5}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        });

        let mut saw_timings = None;
        let res = crate::adapters::stream_chat(
            &client,
            StreamRequest {
                service: &service_by_id("litert"),
                credentials: &ServiceCredentials {
                    base_url: format!("http://{addr}"),
                    ..Default::default()
                },
                messages: &[],
                system_prompt: None,
                tools: &[],
                previous_response_id: None,
                request_timeout: Some(Duration::from_secs(5)),
            },
            None,
            |ev| {
                if let StreamEvent::Timings(t) = ev {
                    saw_timings = Some(t);
                }
            },
        )
        .await
        .unwrap();

        assert!(!res.streamed);
        assert_eq!(res.text, "Whole answer");
        assert_eq!(res.reasoning.as_deref(), Some("Step 1"));
        assert_eq!(res.usage.input_tokens, Some(15));
        assert_eq!(res.usage.output_tokens, Some(5));
        let t = saw_timings.expect("timings event emitted");
        assert_eq!(t.generated_tokens, 5);
        assert!((t.tokens_per_second - 42.5).abs() < 0.01);
    }

    #[tokio::test]
    async fn idle_watchdog_respects_active_requests_and_unloads_cleanly_to_uninitialized() {
        let cfg = LlamaLaunchConfig::default();
        let engine = LocalLlamaEngine::new(Client::new(), cfg.clone())
            .with_idle_unload_override(Some(Duration::from_millis(80)));

        // Spawn a real lightweight long-lived child process with piped stdout/stderr to exercise
        // the exact async `terminate_child_and_drainers` + status-update path without self-abort.
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("ping.exe");
            c.args(["-n", "30", "127.0.0.1"])
                .creation_flags(CREATE_NO_WINDOW);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = Command::new("sleep");
            c.arg("30");
            c
        };
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn dummy child");
        let stdout_task = child
            .stdout
            .take()
            .map(|out| spawn_log_drainer(out, engine.inner.clone()));
        let stderr_task = child
            .stderr
            .take()
            .map(|err| spawn_log_drainer(err, engine.inner.clone()));

        {
            let mut state = engine.inner.lifecycle.lock().await;
            state.child = Some(child);
            state.stdout_task = stdout_task;
            state.stderr_task = stderr_task;
            state.base_url = Some("http://127.0.0.1:18089".to_string());
            state.owns_process = true;
            state.active_model_path = Some(PathBuf::from(r"C:\models\dummy.gguf"));
            state.active_model_id = Some("custom-dummy".to_string());
            state.active_config = Some(cfg.clone());
            state.active_backend = Some(HardwareBackend::Cpu);
            state.context_window_tokens = 4_096;
            engine.touch_activity();
            state.idle_generation = state.idle_generation.wrapping_add(1);
            let generation = state.idle_generation;
            state.idle_task = engine.spawn_idle_watchdog(&cfg, generation);
            engine.update_status_from_state(&state, LocalEngineState::Ready, None, Some(vec![]));
        }

        // While an active request is in flight, the watchdog must NOT unload even past the idle deadline.
        {
            let _guard = ActiveRequestGuard::new(&engine.inner);
            tokio::time::sleep(Duration::from_millis(160)).await;
            let snap = engine.status_snapshot();
            assert_eq!(snap.state, LocalEngineState::Ready);
            assert!(snap.active_server_url.is_some());
        }

        // Once idle, the watchdog must terminate the child, log "stopped", and transition to Uninitialized.
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if engine.status_snapshot().state == LocalEngineState::Uninitialized {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let final_snap = engine.status_snapshot();
        assert_eq!(final_snap.state, LocalEngineState::Uninitialized);
        assert!(final_snap.active_server_url.is_none());
        assert!(final_snap.active_model_path.is_none());
        assert!(!final_snap.is_managed_process);

        let logs = engine.snapshot_logs(0);
        assert!(
            logs.iter()
                .any(|l| l.text.contains("unloading idle llama-server"))
        );
        assert!(logs.iter().any(|l| l.text == "stopped"));
    }
}
