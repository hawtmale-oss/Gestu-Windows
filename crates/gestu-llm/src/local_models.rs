//! Unified in-place local model discovery across GGUF, Basalt/Adamant (`.basalt`), and
//! HuggingFace SafeTensors directories (`config.json` + weight `*.safetensors`).
//!
//! User model folders are always scanned in place (never copying multi-GB weights) up to
//! [`MODEL_FOLDER_SCAN_DEPTH`] levels deep, skipping `.cache`, `.git`, `$RECYCLE.BIN`, and
//! hidden dot-directories.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::local_llama::{
    CUSTOM_MODEL_ID_PREFIX, DEFAULT_CONTEXT_TOKENS, LocalModelEntry, MAX_CONTEXT_TOKENS,
    MODEL_FOLDER_SCAN_DEPTH, extract_quant_from_filename, find_mmproj_file, is_gguf_extension,
    is_mmproj_filename,
};

/// On-disk weight format for a local model.
/// Defaults to [`LocalModelFormat::Gguf`] for backward-compatible deserialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LocalModelFormat {
    #[default]
    Gguf,
    Basalt,
    SafeTensors,
}

impl LocalModelFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Gguf => "GGUF",
            Self::Basalt => "Basalt",
            Self::SafeTensors => "SafeTensors",
        }
    }

    pub fn badge(&self) -> &'static str {
        match self {
            Self::Gguf => "GGUF",
            Self::Basalt => "BASALT",
            Self::SafeTensors => "HF",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "basalt" | "adamant" => Self::Basalt,
            "safetensors" | "hf" | "huggingface" => Self::SafeTensors,
            _ => Self::Gguf,
        }
    }

    /// Detects the model format from a direct file or directory path on disk.
    pub fn detect_from_path(path: &Path) -> Option<Self> {
        if path.is_file() {
            let name = path.file_name()?.to_str()?;
            if is_gguf_extension(name) && !is_mmproj_filename(name) {
                return Some(Self::Gguf);
            }
            if is_basalt_extension(name) {
                return Some(Self::Basalt);
            }
            return None;
        }
        if path.is_dir() && is_safetensors_model_dir(path) {
            return Some(Self::SafeTensors);
        }
        None
    }
}

/// Pure-Rust metadata extracted from a HuggingFace `config.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SafeTensorsConfigMetadata {
    pub model_type: Option<String>,
    pub architecture: Option<String>,
    pub quantization: Option<String>,
    pub supports_vision: bool,
    pub context_length: Option<u32>,
}

/// Curated downloadable local GGUF model catalog entry for Settings / Local AI discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CuratedLocalModel {
    pub id: &'static str,
    pub display_name: &'static str,
    pub file_name: &'static str,
    pub primary_repo: &'static str,
    pub mirror_repos: &'static [&'static str],
    pub download_url: &'static str,
    pub size_bytes: u64,
    pub gpu_memory_mb: u32,
    pub min_system_ram_gb: u32,
    pub default_context_tokens: u32,
    pub max_context_tokens: u32,
    pub quantization: &'static str,
    pub architecture: &'static str,
    pub supports_vision: bool,
    pub vision_mmproj_note: Option<&'static str>,
    pub hardware_note: &'static str,
}

/// Verified HuggingFace GGUF repositories for Meta's open-weight Muse Glimmer 1.5 (30B) multimodal model.
pub const MUSE_GLIMMER_1_5_30B_GGUF_REPOS: &[&str] = &[
    "unsloth/Muse-Glimmer-1.5-30B-GGUF",
    "meta-models/Muse-Glimmer-1.5-30B-GGUF",
];

/// Returns curated local GGUF models suitable for desktop/workstation Windows PCs.
pub fn curated_local_models() -> Vec<CuratedLocalModel> {
    vec![CuratedLocalModel {
        id: "muse-glimmer-1.5-30b-gguf",
        display_name: "Muse Glimmer 1.5 30B",
        file_name: "Muse-Glimmer-1.5-30B-Q4_K_M.gguf",
        primary_repo: "unsloth/Muse-Glimmer-1.5-30B-GGUF",
        mirror_repos: &["meta-models/Muse-Glimmer-1.5-30B-GGUF"],
        download_url: "https://huggingface.co/unsloth/Muse-Glimmer-1.5-30B-GGUF",
        size_bytes: 19_300_000_000,
        gpu_memory_mb: 20_480,
        min_system_ram_gb: 32,
        default_context_tokens: DEFAULT_CONTEXT_TOKENS,
        max_context_tokens: 1_048_576,
        quantization: "Q4_K_M",
        architecture: "muse-glimmer",
        supports_vision: true,
        vision_mmproj_note: Some(
            "Download the companion mmproj-*.gguf vision projector from unsloth/Muse-Glimmer-1.5-30B-GGUF or meta-models/Muse-Glimmer-1.5-30B-GGUF into the same folder to enable desktop screenshot & image vision.",
        ),
        hardware_note: "Recommended for 24 GB GPU VRAM or 32 GB+ system RAM (1M native context, desktop GUI vision + controllable reasoning).",
    }]
}

/// Converts [`curated_local_models`] into [`LocalModelEntry`] rows for local model pickers and catalogs.
pub fn curated_local_model_entries() -> Vec<LocalModelEntry> {
    curated_local_models()
        .into_iter()
        .map(|m| LocalModelEntry {
            id: m.id.to_string(),
            display_name: m.display_name.to_string(),
            file_name: m.file_name.to_string(),
            file_path: None,
            size_bytes: m.size_bytes,
            download_url: m.download_url.to_string(),
            sha256: String::new(),
            gpu_memory_mb: m.gpu_memory_mb,
            default_context_tokens: m.default_context_tokens,
            max_context_tokens: m.max_context_tokens,
            kv_per_token_bytes: 50_000,
            is_recommended: true,
            is_imported: false,
            format: LocalModelFormat::Gguf.as_str().to_string(),
            quantization: Some(m.quantization.to_string()),
            architecture: Some(m.architecture.to_string()),
            supports_vision: m.supports_vision,
            mmproj_path: None,
        })
        .collect()
}

fn infer_gguf_family_hints(file_name: &str) -> (Option<String>, Option<u32>) {
    let lower = file_name.to_ascii_lowercase();
    if lower.contains("muse-glimmer-1.5") || lower.contains("muse_glimmer_1.5") {
        return (Some("muse-glimmer".to_string()), Some(1_048_576));
    }
    if lower.contains("muse-glimmer") || lower.contains("muse_glimmer") {
        return (Some("muse-glimmer".to_string()), Some(131_072));
    }
    (None, None)
}

/// Unified metadata for a discovered local model across GGUF, Basalt, and SafeTensors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredLocalModel {
    pub id: String,
    pub display_name: String,
    pub file_name: String,
    pub file_path: PathBuf,
    pub size_bytes: u64,
    #[serde(default)]
    pub format: LocalModelFormat,
    pub quantization: Option<String>,
    pub architecture: Option<String>,
    pub model_type: Option<String>,
    pub supports_vision: bool,
    pub context_length: Option<u32>,
    pub mmproj_path: Option<PathBuf>,
    pub sibling_basalt_path: Option<PathBuf>,
}

/// True when `file_name` ends with `.basalt` (case-insensitive) and has a non-empty stem.
pub fn is_basalt_extension(file_name: &str) -> bool {
    let base = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    let Some((stem, ext)) = base.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && ext.eq_ignore_ascii_case("basalt")
}

/// True when `file_name` is a model weight `.safetensors` file (excluding hidden files,
/// auxiliary `mtp.safetensors` drafters, and `mmproj` vision projectors).
pub fn is_safetensors_weight_file(file_name: &str) -> bool {
    let base = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    if base.starts_with('.') {
        return false;
    }
    let lower = base.to_ascii_lowercase();
    if !lower.ends_with(".safetensors") || lower == ".safetensors" {
        return false;
    }
    if lower == "mtp.safetensors"
        || lower.ends_with("-mtp.safetensors")
        || lower.ends_with("_mtp.safetensors")
        || lower.contains("mmproj")
    {
        return false;
    }
    true
}

/// Returns `true` when `dir` is a HuggingFace SafeTensors model directory containing `config.json`
/// and at least one main weight `*.safetensors` file.
pub fn is_safetensors_model_dir(dir: &Path) -> bool {
    if !dir.is_dir() || !dir.join("config.json").is_file() {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let p = e.path();
        p.is_file()
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_safetensors_weight_file)
    })
}

/// Sums the byte sizes of all non-hidden `*.safetensors` files in `dir`.
pub fn safetensors_dir_total_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !p.is_file() {
                return None;
            }
            let name = p.file_name()?.to_str()?;
            if name.starts_with('.') || !name.to_ascii_lowercase().ends_with(".safetensors") {
                return None;
            }
            std::fs::metadata(&p).ok().map(|m| m.len())
        })
        .sum()
}

/// Parses a HuggingFace `config.json` in pure Rust to extract architecture, quantization,
/// vision support, and context length.
pub fn parse_safetensors_config(config_json_path: &Path) -> Option<SafeTensorsConfigMetadata> {
    let raw = std::fs::read_to_string(config_json_path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    parse_safetensors_config_value(&val)
}

pub fn parse_safetensors_config_value(val: &Value) -> Option<SafeTensorsConfigMetadata> {
    let obj = val.as_object()?;
    let model_type = obj
        .get("model_type")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let architecture = obj
        .get("architectures")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let quantization = obj
        .get("quantization_config")
        .and_then(|q| {
            q.get("quant_algo")
                .and_then(|v| v.as_str())
                .or_else(|| q.get("quant_method").and_then(|v| v.as_str()))
                .or_else(|| q.get("bits").and_then(|v| v.as_u64()).map(|_| ""))
        })
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            obj.get("quantization_config")
                .and_then(|q| q.get("bits").and_then(|v| v.as_u64()))
                .map(|b| format!("{b}BIT"))
        })
        .or_else(|| {
            obj.get("dtype")
                .or_else(|| obj.get("torch_dtype"))
                .or_else(|| {
                    obj.get("text_config")
                        .and_then(|tc| tc.get("torch_dtype").or_else(|| tc.get("dtype")))
                })
                .and_then(|v| v.as_str())
                .map(normalize_dtype_label)
        });

    let supports_vision = obj.get("vision_config").is_some_and(|v| !v.is_null());

    let ctx_u64 = obj
        .get("text_config")
        .and_then(|tc| {
            tc.get("model_max_length")
                .or_else(|| tc.get("max_position_embeddings"))
                .and_then(|v| v.as_u64())
        })
        .or_else(|| {
            obj.get("model_max_length")
                .or_else(|| obj.get("max_position_embeddings"))
                .and_then(|v| v.as_u64())
        });
    let context_length = ctx_u64.and_then(|n| u32::try_from(n).ok().filter(|&c| c > 0));

    Some(SafeTensorsConfigMetadata {
        model_type,
        architecture,
        quantization,
        supports_vision,
        context_length,
    })
}

fn normalize_dtype_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bfloat16" | "bf16" => "BF16".into(),
        "float16" | "fp16" | "f16" => "FP16".into(),
        "float32" | "fp32" | "f32" => "FP32".into(),
        "float8_e4m3fn" | "fp8" => "FP8".into(),
        other => other.to_ascii_uppercase(),
    }
}

/// Extracts a quantization label from a `.basalt` filename (e.g., `NVFP4-q8`, `NVFP4`, `MXFP8`, `FP8`).
pub fn extract_basalt_quant_from_filename(file_name: &str) -> Option<String> {
    if let Some(q) = extract_quant_from_filename(file_name) {
        return Some(q);
    }
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let tokens: Vec<String> = stem
        .split(['-', '_', '.', ' '])
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_uppercase())
        .collect();
    for (idx, tok) in tokens.iter().enumerate() {
        if matches!(
            tok.as_str(),
            "NVFP4" | "MXFP8" | "FP8" | "FP4" | "INT4" | "INT8" | "W4A16" | "W8A8"
        ) {
            if let Some(next) = tokens.get(idx + 1)
                && (next == "Q8" || next == "Q4" || next == "Q6" || next == "FP8")
            {
                return Some(format!("{tok}-{next}"));
            }
            return Some(tok.clone());
        }
    }
    None
}

/// Fast, non-intrusive detection of whether a `.basalt` pack includes a vision encoder.
/// Reads at most 64 KiB of the pack header (never loading weights) and falls back to filename hints.
pub fn detect_basalt_vision_support(path: &Path) -> bool {
    if let Ok(mut f) = std::fs::File::open(path) {
        let mut buf = vec![0u8; 64 * 1024];
        if let Ok(n) = f.read(&mut buf) {
            let text = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
            if text.contains("\"vision\"")
                || text.contains("vision_config")
                || text.contains("inkling2_vision")
                || text.contains("visual.")
                || text.contains("vit.")
            {
                return true;
            }
        }
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    name.contains("vision") || name.contains("-vl") || name.contains("inkling-2")
}

fn normalize_match_key(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Checks the parent directory of a SafeTensors model folder for a matching sibling `.basalt` pack
/// (for example `E:\Models\Inkling-2-Mini` <-> `E:\Models\Inkling-2-Mini-NVFP4-q8.basalt`).
pub fn find_sibling_basalt_pack(model_dir: &Path) -> Option<PathBuf> {
    let dir_name = model_dir.file_name()?.to_str()?;
    let parent = model_dir.parent()?;
    let dir_key = normalize_match_key(dir_name);
    if dir_key.len() < 4 {
        return None;
    }

    let Ok(entries) = std::fs::read_dir(parent) else {
        return None;
    };
    let mut matches: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            if !p.is_file() {
                return false;
            }
            let Some(fname) = p.file_name().and_then(|s| s.to_str()) else {
                return false;
            };
            if !is_basalt_extension(fname) {
                return false;
            }
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let stem_key = normalize_match_key(stem);
            stem_key.starts_with(&dir_key) || dir_key.starts_with(&stem_key)
        })
        .collect();
    matches.sort();
    matches.into_iter().next()
}

/// Returns `true` when a SafeTensors architecture is a custom Basalt/Adamant architecture
/// (such as `inkling2_loop`) that standard generic HF runners cannot execute directly.
pub fn requires_basalt_delegation(meta: &SafeTensorsConfigMetadata) -> bool {
    if let Some(mt) = meta.model_type.as_deref() {
        let lower = mt.to_ascii_lowercase();
        if lower.contains("inkling2") || lower == "qwen3_next" || lower == "qwen4_exp" {
            return true;
        }
    }
    if let Some(arch) = meta.architecture.as_deref() {
        let lower = arch.to_ascii_lowercase();
        if lower.contains("inkling2") {
            return true;
        }
    }
    false
}

fn should_skip_dir_name(name: &str) -> bool {
    name.starts_with('.')
        || name.eq_ignore_ascii_case("$RECYCLE.BIN")
        || name.eq_ignore_ascii_case("System Volume Information")
}

/// Collects `dir` and its subdirectories up to `depth` levels deep, skipping `.cache`, `.git`,
/// `$RECYCLE.BIN`, and any hidden dot-directories.
fn collect_unified_scan_dirs(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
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
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if should_skip_dir_name(name) {
            continue;
        }
        collect_unified_scan_dirs(&path, depth - 1, out);
    }
}

fn allocate_unique_id(stem: &str, seen_ids: &mut HashSet<String>) -> String {
    let mut id = format!("{CUSTOM_MODEL_ID_PREFIX}{stem}");
    let mut n = 2usize;
    while !seen_ids.insert(id.to_ascii_lowercase()) {
        id = format!("{CUSTOM_MODEL_ID_PREFIX}{stem}-{n}");
        n += 1;
    }
    id
}

/// Discovers GGUF (`*.gguf`), Basalt (`*.basalt`), and HuggingFace SafeTensors directories
/// (`config.json` + weight `*.safetensors`) in place across `models_dir` and `extra_dirs`.
pub fn discover_all_local_models_in(
    models_dir: &Path,
    extra_dirs: &[PathBuf],
) -> Vec<DiscoveredLocalModel> {
    let mut dirs_to_scan = Vec::new();
    if models_dir.is_dir() {
        collect_unified_scan_dirs(models_dir, 2, &mut dirs_to_scan);
    }
    for extra in extra_dirs {
        collect_unified_scan_dirs(extra, MODEL_FOLDER_SCAN_DEPTH, &mut dirs_to_scan);
    }
    if dirs_to_scan.is_empty() {
        return Vec::new();
    }

    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut found: Vec<DiscoveredLocalModel> = Vec::new();

    for dir in dirs_to_scan {
        // 1. Check if this directory itself is a HuggingFace SafeTensors model directory.
        if is_safetensors_model_dir(&dir) {
            let canonical = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if seen_paths.insert(canonical) {
                let dir_name = dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("safetensors-model")
                    .to_string();
                let meta = parse_safetensors_config(&dir.join("config.json")).unwrap_or_default();
                let size_bytes = safetensors_dir_total_bytes(&dir);
                let sibling_basalt_path = find_sibling_basalt_pack(&dir);
                let id = allocate_unique_id(&dir_name, &mut seen_ids);
                found.push(DiscoveredLocalModel {
                    id,
                    display_name: dir_name.clone(),
                    file_name: dir_name,
                    file_path: dir.clone(),
                    size_bytes,
                    format: LocalModelFormat::SafeTensors,
                    quantization: meta.quantization,
                    architecture: meta.architecture.or_else(|| meta.model_type.clone()),
                    model_type: meta.model_type,
                    supports_vision: meta.supports_vision,
                    context_length: meta.context_length,
                    mmproj_path: None,
                    sibling_basalt_path,
                });
            }
            continue;
        }

        // 2. Scan files inside `dir` for `.gguf` and `.basalt`.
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
            if file_name.starts_with('.') {
                continue;
            }

            if is_gguf_extension(file_name) && !is_mmproj_filename(file_name) {
                // Multi-shard GGUF files (`*-00001-of-00004.gguf` .. `*-00004-of-00004.gguf`):
                // skip secondary shards so they don't appear as broken duplicates, and sum total
                // bytes across all shards onto shard 1.
                if let Some((base, index, count, ext)) = parse_gguf_shard(file_name) {
                    if index != 1 {
                        continue;
                    }
                    let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                    if !seen_paths.insert(canonical) {
                        continue;
                    }
                    let size_bytes: u64 = (1..=count)
                        .filter_map(|i| {
                            let part =
                                path.with_file_name(format!("{base}-{i:05}-of-{count:05}.{ext}"));
                            std::fs::metadata(part).ok().map(|m| m.len())
                        })
                        .sum();
                    let id = allocate_unique_id(base, &mut seen_ids);
                    let quantization = extract_quant_from_filename(file_name);
                    let mmproj_path = find_mmproj_file(&path);
                    let (architecture, context_length) = infer_gguf_family_hints(file_name);
                    found.push(DiscoveredLocalModel {
                        id,
                        display_name: base.to_string(),
                        file_name: file_name.to_string(),
                        file_path: path,
                        size_bytes,
                        format: LocalModelFormat::Gguf,
                        quantization,
                        architecture,
                        model_type: None,
                        supports_vision: mmproj_path.is_some(),
                        context_length,
                        mmproj_path,
                        sibling_basalt_path: None,
                    });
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
                let id = allocate_unique_id(stem, &mut seen_ids);
                let quantization = extract_quant_from_filename(file_name);
                let mmproj_path = find_mmproj_file(&path);
                let (architecture, context_length) = infer_gguf_family_hints(file_name);
                found.push(DiscoveredLocalModel {
                    id,
                    display_name: stem.to_string(),
                    file_name: file_name.to_string(),
                    file_path: path,
                    size_bytes,
                    format: LocalModelFormat::Gguf,
                    quantization,
                    architecture,
                    model_type: None,
                    supports_vision: mmproj_path.is_some(),
                    context_length,
                    mmproj_path,
                    sibling_basalt_path: None,
                });
            } else if is_basalt_extension(file_name) {
                let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if !seen_paths.insert(canonical) {
                    continue;
                }
                let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(file_name);
                let id = allocate_unique_id(stem, &mut seen_ids);
                let quantization = extract_basalt_quant_from_filename(file_name);
                let supports_vision = detect_basalt_vision_support(&path);
                found.push(DiscoveredLocalModel {
                    id,
                    display_name: stem.to_string(),
                    file_name: file_name.to_string(),
                    file_path: path,
                    size_bytes,
                    format: LocalModelFormat::Basalt,
                    quantization,
                    architecture: Some("basalt".into()),
                    model_type: None,
                    supports_vision,
                    context_length: None,
                    mmproj_path: None,
                    sibling_basalt_path: None,
                });
            }
        }
    }

    found.sort_by(|a, b| {
        a.file_name
            .to_ascii_lowercase()
            .cmp(&b.file_name.to_ascii_lowercase())
    });
    found
}

/// Parses a multi-shard GGUF filename (`<base>-00001-of-00004.gguf`).
fn parse_gguf_shard(file_name: &str) -> Option<(&str, u32, u32, &str)> {
    let (stem, ext) = file_name.rsplit_once('.')?;
    let (left, total) = stem.rsplit_once("-of-")?;
    let (base, index) = left.rsplit_once('-')?;
    if index.len() != 5 || total.len() != 5 {
        return None;
    }
    let idx: u32 = index.parse().ok()?;
    let cnt: u32 = total.parse().ok()?;
    if idx == 0 || cnt == 0 || idx > cnt {
        return None;
    }
    Some((base, idx, cnt, ext))
}

/// Converts unified discovered models (GGUF + Basalt + SafeTensors) into `LocalModelEntry` rows
/// for Settings and the Model Picker.
pub fn discover_unified_local_model_entries_in(
    models_dir: &Path,
    extra_dirs: &[PathBuf],
) -> Vec<LocalModelEntry> {
    let canonical_root =
        std::fs::canonicalize(models_dir).unwrap_or_else(|_| models_dir.to_path_buf());
    discover_all_local_models_in(models_dir, extra_dirs)
        .into_iter()
        .map(|m| {
            let size_mb = (m.size_bytes / (1024 * 1024)).max(1) as u32;
            let is_imported = std::fs::canonicalize(&m.file_path)
                .unwrap_or_else(|_| m.file_path.clone())
                .starts_with(&canonical_root);
            let max_ctx = m
                .context_length
                .map(|c| c.min(1_048_576))
                .unwrap_or(MAX_CONTEXT_TOKENS);
            let default_ctx = DEFAULT_CONTEXT_TOKENS.min(max_ctx);
            LocalModelEntry {
                id: m.id,
                display_name: m.display_name,
                file_name: m.file_name,
                file_path: Some(m.file_path),
                size_bytes: m.size_bytes,
                download_url: String::new(),
                sha256: String::new(),
                gpu_memory_mb: size_mb.saturating_add(size_mb / 10).saturating_add(300),
                default_context_tokens: default_ctx,
                max_context_tokens: max_ctx,
                kv_per_token_bytes: 50_000,
                is_recommended: false,
                is_imported,
                format: m.format.as_str().to_string(),
                quantization: m.quantization,
                architecture: m.architecture,
                supports_vision: m.supports_vision,
                mmproj_path: m.mmproj_path,
            }
        })
        .collect()
}

/// Resolves a model identifier, display name, filename, or direct on-disk path across all three
/// supported local formats (GGUF, Basalt, SafeTensors).
pub fn resolve_local_model_in(
    models_dir: &Path,
    extra_dirs: &[PathBuf],
    model_id_or_path: &str,
) -> Option<DiscoveredLocalModel> {
    let trimmed = model_id_or_path.trim();
    if !trimmed.is_empty() {
        let direct = PathBuf::from(trimmed);
        if let Some(format) = LocalModelFormat::detect_from_path(&direct) {
            let file_name = direct
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(trimmed)
                .to_string();
            let stem = match format {
                LocalModelFormat::SafeTensors => file_name.clone(),
                _ => direct
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&file_name)
                    .to_string(),
            };
            return match format {
                LocalModelFormat::Gguf => {
                    let mmproj_path = find_mmproj_file(&direct);
                    let (architecture, context_length) = infer_gguf_family_hints(&file_name);
                    Some(DiscoveredLocalModel {
                        id: format!("{CUSTOM_MODEL_ID_PREFIX}{stem}"),
                        display_name: stem,
                        file_name: file_name.clone(),
                        size_bytes: std::fs::metadata(&direct).map(|m| m.len()).unwrap_or(0),
                        file_path: direct,
                        format,
                        quantization: extract_quant_from_filename(&file_name),
                        architecture,
                        model_type: None,
                        supports_vision: mmproj_path.is_some(),
                        context_length,
                        mmproj_path,
                        sibling_basalt_path: None,
                    })
                }
                LocalModelFormat::Basalt => Some(DiscoveredLocalModel {
                    id: format!("{CUSTOM_MODEL_ID_PREFIX}{stem}"),
                    display_name: stem,
                    file_name: file_name.clone(),
                    size_bytes: std::fs::metadata(&direct).map(|m| m.len()).unwrap_or(0),
                    supports_vision: detect_basalt_vision_support(&direct),
                    file_path: direct,
                    format,
                    quantization: extract_basalt_quant_from_filename(&file_name),
                    architecture: Some("basalt".into()),
                    model_type: None,
                    context_length: None,
                    mmproj_path: None,
                    sibling_basalt_path: None,
                }),
                LocalModelFormat::SafeTensors => {
                    let meta =
                        parse_safetensors_config(&direct.join("config.json")).unwrap_or_default();
                    let size_bytes = safetensors_dir_total_bytes(&direct);
                    let sibling_basalt_path = find_sibling_basalt_pack(&direct);
                    Some(DiscoveredLocalModel {
                        id: format!("{CUSTOM_MODEL_ID_PREFIX}{stem}"),
                        display_name: stem,
                        file_name,
                        file_path: direct,
                        size_bytes,
                        format,
                        quantization: meta.quantization,
                        architecture: meta.architecture.or_else(|| meta.model_type.clone()),
                        model_type: meta.model_type,
                        supports_vision: meta.supports_vision,
                        context_length: meta.context_length,
                        mmproj_path: None,
                        sibling_basalt_path,
                    })
                }
            };
        }
    }

    let discovered = discover_all_local_models_in(models_dir, extra_dirs);
    if trimmed.is_empty() {
        return discovered.into_iter().next();
    }
    discovered.into_iter().find(|m| {
        m.id.eq_ignore_ascii_case(trimmed)
            || m.file_name.eq_ignore_ascii_case(trimmed)
            || m.display_name.eq_ignore_ascii_case(trimmed)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn make_temp_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn local_model_format_serde_defaults_to_gguf() {
        #[derive(Deserialize)]
        struct Legacy {
            #[serde(default)]
            format: LocalModelFormat,
        }
        let parsed: Legacy = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed.format, LocalModelFormat::Gguf);
        assert_eq!(
            LocalModelFormat::from_str_lossy("basalt"),
            LocalModelFormat::Basalt
        );
        assert_eq!(
            LocalModelFormat::from_str_lossy("SafeTensors"),
            LocalModelFormat::SafeTensors
        );
        assert_eq!(LocalModelFormat::Basalt.badge(), "BASALT");
        assert_eq!(LocalModelFormat::SafeTensors.badge(), "HF");
    }

    #[test]
    fn unified_discovery_detects_gguf_basalt_and_safetensors_in_place() {
        let root = make_temp_dir("gestu-unified-models");
        let managed = root.join("managed");
        let library = root.join("E_Models");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::create_dir_all(&library).unwrap();

        // 1. GGUF model + mmproj projector (mmproj must not appear as standalone model)
        std::fs::write(
            library.join("Ternary-Bonsai-2.5-27B-Q2_0.gguf"),
            vec![1u8; 4096],
        )
        .unwrap();
        std::fs::write(library.join("mmproj-Bonsai-BF16.gguf"), vec![2u8; 512]).unwrap();

        // 2. Basalt pack with vision header marker
        let basalt_path = library.join("Inkling-2-Mini-NVFP4-q8.basalt");
        std::fs::write(&basalt_path, b"BASALT\0{\"vision_config\":{\"layers\":23}}").unwrap();

        // 3. HF SafeTensors directory matching realistic Inkling-2-Mini config.json
        let st_dir = library.join("Inkling-2-Mini");
        std::fs::create_dir_all(st_dir.join(".cache").join("huggingface")).unwrap();
        std::fs::write(
            st_dir.join("config.json"),
            r#"{
              "dtype": "bfloat16",
              "architectures": ["Inkling2LoopForConditionalGeneration"],
              "model_type": "inkling2_loop",
              "text_config": { "model_max_length": 1048576, "torch_dtype": "bfloat16" },
              "vision_config": { "model_type": "inkling2_vision", "num_hidden_layers": 23 },
              "quantization_config": { "quant_method": "modelopt", "quant_algo": "NVFP4" }
            }"#,
        )
        .unwrap();
        std::fs::write(
            st_dir.join("model-00001-of-00001.safetensors"),
            vec![3u8; 8192],
        )
        .unwrap();
        std::fs::write(st_dir.join("mtp.safetensors"), vec![4u8; 2048]).unwrap();

        // 4. Directory with ONLY mtp.safetensors (must be excluded!)
        let mtp_only = library.join("MtpOnlyDir");
        std::fs::create_dir_all(&mtp_only).unwrap();
        std::fs::write(mtp_only.join("config.json"), r#"{"model_type":"llama"}"#).unwrap();
        std::fs::write(mtp_only.join("mtp.safetensors"), vec![0u8; 1024]).unwrap();

        // 5. Skipped dirs: .git, .cache, $RECYCLE.BIN
        for skip in [".git", ".cache", "$RECYCLE.BIN"] {
            let d = library.join(skip);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("hidden.gguf"), vec![0u8; 1024]).unwrap();
            std::fs::write(d.join("hidden.basalt"), vec![0u8; 1024]).unwrap();
        }

        let found = discover_all_local_models_in(&managed, std::slice::from_ref(&library));
        assert_eq!(
            found.len(),
            3,
            "expected exactly GGUF + Basalt + SafeTensors: {found:#?}"
        );

        let gguf = found
            .iter()
            .find(|m| m.format == LocalModelFormat::Gguf)
            .unwrap();
        assert_eq!(gguf.display_name, "Ternary-Bonsai-2.5-27B-Q2_0");
        assert_eq!(gguf.quantization.as_deref(), Some("Q2_0"));
        assert!(gguf.supports_vision);
        assert!(gguf.mmproj_path.is_some());

        let basalt = found
            .iter()
            .find(|m| m.format == LocalModelFormat::Basalt)
            .unwrap();
        assert_eq!(basalt.display_name, "Inkling-2-Mini-NVFP4-q8");
        assert_eq!(basalt.quantization.as_deref(), Some("NVFP4-Q8"));
        assert!(basalt.supports_vision);

        let st = found
            .iter()
            .find(|m| m.format == LocalModelFormat::SafeTensors)
            .unwrap();
        assert_eq!(st.display_name, "Inkling-2-Mini");
        assert_eq!(st.model_type.as_deref(), Some("inkling2_loop"));
        assert_eq!(
            st.architecture.as_deref(),
            Some("Inkling2LoopForConditionalGeneration")
        );
        assert_eq!(st.quantization.as_deref(), Some("NVFP4"));
        assert!(st.supports_vision);
        assert_eq!(st.context_length, Some(1_048_576));
        assert_eq!(st.size_bytes, 8192 + 2048);
        assert_eq!(
            st.sibling_basalt_path.as_deref(),
            Some(basalt_path.as_path())
        );

        // Unified LocalModelEntry conversion exposes all three with proper formats.
        let entries =
            discover_unified_local_model_entries_in(&managed, std::slice::from_ref(&library));
        assert_eq!(entries.len(), 3);
        assert!(
            entries
                .iter()
                .any(|e| e.model_format() == LocalModelFormat::Gguf)
        );
        assert!(
            entries
                .iter()
                .any(|e| e.model_format() == LocalModelFormat::Basalt)
        );
        assert!(
            entries
                .iter()
                .any(|e| e.model_format() == LocalModelFormat::SafeTensors)
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn multi_shard_gguf_deduplicates_to_first_shard_with_combined_size() {
        let root = make_temp_dir("gestu-sharded-gguf");
        let managed = root.join("managed");
        let library = root.join("library");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::create_dir_all(&library).unwrap();

        std::fs::write(
            library.join("BigModel-Q4_K_M-00001-of-00003.gguf"),
            vec![1u8; 4096],
        )
        .unwrap();
        std::fs::write(
            library.join("BigModel-Q4_K_M-00002-of-00003.gguf"),
            vec![2u8; 4096],
        )
        .unwrap();
        std::fs::write(
            library.join("BigModel-Q4_K_M-00003-of-00003.gguf"),
            vec![3u8; 2048],
        )
        .unwrap();

        let found = discover_all_local_models_in(&managed, std::slice::from_ref(&library));
        assert_eq!(
            found.len(),
            1,
            "expected 1 combined shard entry, got {found:#?}"
        );
        assert_eq!(found[0].file_name, "BigModel-Q4_K_M-00001-of-00003.gguf");
        assert_eq!(found[0].size_bytes, 4096 + 4096 + 2048);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn curated_catalog_and_discovery_support_muse_glimmer_1_5_30b_gguf_with_mmproj() {
        let curated = curated_local_models();
        let glimmer = curated
            .iter()
            .find(|m| m.id == "muse-glimmer-1.5-30b-gguf")
            .expect("Muse Glimmer 1.5 30B GGUF must be in curated local catalog");
        assert_eq!(glimmer.primary_repo, "unsloth/Muse-Glimmer-1.5-30B-GGUF");
        assert!(
            glimmer
                .mirror_repos
                .contains(&"meta-models/Muse-Glimmer-1.5-30B-GGUF")
        );
        assert!(glimmer.supports_vision);
        assert_eq!(glimmer.max_context_tokens, 1_048_576);
        assert!(
            glimmer
                .vision_mmproj_note
                .is_some_and(|n| n.contains("mmproj"))
        );

        let entries = curated_local_model_entries();
        let entry = entries
            .iter()
            .find(|e| e.id == "muse-glimmer-1.5-30b-gguf")
            .expect("curated entry");
        assert_eq!(entry.model_format(), LocalModelFormat::Gguf);
        assert!(entry.supports_vision);
        assert_eq!(entry.max_context_tokens, 1_048_576);

        // On-disk discovery pairs mmproj and resolves 1M native context + muse-glimmer architecture.
        let root = make_temp_dir("gestu-glimmer-gguf");
        let managed = root.join("managed");
        let library = root.join("library");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::create_dir_all(&library).unwrap();
        std::fs::write(
            library.join("Muse-Glimmer-1.5-30B-Q4_K_M.gguf"),
            vec![1u8; 4096],
        )
        .unwrap();
        std::fs::write(
            library.join("mmproj-Muse-Glimmer-1.5-30B-BF16.gguf"),
            vec![2u8; 1024],
        )
        .unwrap();

        let discovered =
            discover_unified_local_model_entries_in(&managed, std::slice::from_ref(&library));
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].architecture.as_deref(), Some("muse-glimmer"));
        assert_eq!(discovered[0].quantization.as_deref(), Some("Q4_K_M"));
        assert!(discovered[0].supports_vision);
        assert!(discovered[0].mmproj_path.is_some());
        assert_eq!(discovered[0].max_context_tokens, 1_048_576);

        let _ = std::fs::remove_dir_all(&root);
    }
}
