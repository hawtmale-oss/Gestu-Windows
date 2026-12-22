//! Pinned on-device Sherpa-ONNX offline speech-recognition (ASR) model catalog & downloader.
//!
//! Streaming Zipformer handles low-latency live partials, wake words, and endpoint detection;
//! the selected offline ASR model performs high-accuracy final transcription with proper
//! punctuation and capitalization.
//!
//! Layout under `<data_dir>`:
//! - `speech/jenny-en-v1/sherpa-onnx-whisper-base.en/` — built-in Whisper Base English (shipped in pack)
//! - `speech/asr/<asr_id>/` — optional upgraded high-accuracy models (Parakeet TDT, Whisper Small, etc.)

use crate::pack;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub const ASR_SUBDIR: &str = "speech/asr";
pub const DEFAULT_ASR_MODEL_ID: &str = "whisper-base.en";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SherpaAsrKind {
    Whisper,
    NemoTransducer,
}

#[derive(Debug, Clone, Copy)]
pub struct SherpaAsrModel {
    pub id: &'static str,
    pub display_name: &'static str,
    pub summary: &'static str,
    pub badge: &'static str,
    pub approx_size_mb: u32,
    pub kind: SherpaAsrKind,
    pub repo: &'static str,
    pub commit: &'static str,
    pub encoder_path: &'static str,
    pub decoder_path: &'static str,
    pub joiner_path: Option<&'static str>,
    pub tokens_path: &'static str,
    /// Maximum audio duration (seconds) fed in a single decode pass.
    pub max_chunk_secs: usize,
    /// True when the model is bundled inside the base `jenny-en-v1` speech pack.
    pub builtin_in_pack: bool,
}

pub const ASR_MODELS: &[SherpaAsrModel] = &[
    SherpaAsrModel {
        id: "parakeet-tdt-0.6b-v2",
        display_name: "NVIDIA Parakeet TDT 0.6B v2",
        summary: "Highest accuracy English (~1.9% WER) · automatic punctuation & casing · no 30s limit · zero silence hallucinations",
        badge: "Best English",
        approx_size_mb: 630,
        kind: SherpaAsrKind::NemoTransducer,
        repo: "csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8",
        commit: "84b478d541cdbf0c296a7ab5f1e20a6f8f998114",
        encoder_path: "encoder.int8.onnx",
        decoder_path: "decoder.int8.onnx",
        joiner_path: Some("joiner.int8.onnx"),
        tokens_path: "tokens.txt",
        max_chunk_secs: 110,
        builtin_in_pack: false,
    },
    SherpaAsrModel {
        id: "whisper-large-v3-turbo",
        display_name: "Whisper Large-v3-Turbo (Best Accents)",
        summary: "809M Whisper v3 Turbo int8 · strongest accuracy on UK, Liverpool/Scouse, Irish, Scottish & regional accents · fast 4-layer CPU decoder",
        badge: "Best Accents",
        approx_size_mb: 989,
        kind: SherpaAsrKind::Whisper,
        repo: "csukuangfj/sherpa-onnx-whisper-turbo",
        commit: "2ca6ff69fc878651b770880507669577ac41c2ff",
        encoder_path: "turbo-encoder.int8.onnx",
        decoder_path: "turbo-decoder.int8.onnx",
        joiner_path: None,
        tokens_path: "turbo-tokens.txt",
        max_chunk_secs: 26,
        builtin_in_pack: false,
    },
    SherpaAsrModel {
        id: "whisper-distil-small.en",
        display_name: "Whisper Distil-Small English",
        summary: "Fast upgraded English recognizer · sharper on technical terms & names than Whisper Base",
        badge: "Fast Upgrade",
        approx_size_mb: 285,
        kind: SherpaAsrKind::Whisper,
        repo: "csukuangfj/sherpa-onnx-whisper-distil-small.en",
        commit: "0492324bca9e12a6fca0089bb846f2dd723b50d8",
        encoder_path: "distil-small.en-encoder.int8.onnx",
        decoder_path: "distil-small.en-decoder.int8.onnx",
        joiner_path: None,
        tokens_path: "distil-small.en-tokens.txt",
        max_chunk_secs: 26,
        builtin_in_pack: false,
    },
    SherpaAsrModel {
        id: "whisper-small.en",
        display_name: "Whisper Small English",
        summary: "Balanced 244M English Whisper · strong in noisy rooms and across diverse accents",
        badge: "Balanced",
        approx_size_mb: 357,
        kind: SherpaAsrKind::Whisper,
        repo: "csukuangfj/sherpa-onnx-whisper-small.en",
        commit: "d9533f69affd85061aee349af7fea5cb2996dbbe",
        encoder_path: "small.en-encoder.int8.onnx",
        decoder_path: "small.en-decoder.int8.onnx",
        joiner_path: None,
        tokens_path: "small.en-tokens.txt",
        max_chunk_secs: 26,
        builtin_in_pack: false,
    },
    SherpaAsrModel {
        id: "parakeet-tdt-0.6b-v3",
        display_name: "NVIDIA Parakeet TDT 0.6B v3",
        summary: "Top-tier multilingual ASR (English + 24 European languages) · automatic punctuation & long utterances",
        badge: "25 Languages",
        approx_size_mb: 640,
        kind: SherpaAsrKind::NemoTransducer,
        repo: "csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8",
        commit: "47ae16ffe8296c615b38407145d645adf5f9e8c0",
        encoder_path: "encoder.int8.onnx",
        decoder_path: "decoder.int8.onnx",
        joiner_path: Some("joiner.int8.onnx"),
        tokens_path: "tokens.txt",
        max_chunk_secs: 110,
        builtin_in_pack: false,
    },
    SherpaAsrModel {
        id: DEFAULT_ASR_MODEL_ID,
        display_name: "Whisper Base English (Built-in)",
        summary: "Included with the Jenny speech pack · lightweight 74M English recognizer",
        badge: "Built-in",
        approx_size_mb: 153,
        kind: SherpaAsrKind::Whisper,
        repo: "csukuangfj/sherpa-onnx-whisper-base.en",
        commit: "59eea950fc76df2453efb57e6c0fd334548e8ffe",
        encoder_path: pack::FINAL_ENCODER,
        decoder_path: pack::FINAL_DECODER,
        joiner_path: None,
        tokens_path: pack::FINAL_TOKENS,
        max_chunk_secs: 26,
        builtin_in_pack: true,
    },
];

pub fn by_id(id: &str) -> Option<&'static SherpaAsrModel> {
    let trimmed = id.trim();
    ASR_MODELS.iter().find(|m| m.id == trimmed)
}

pub fn default_model() -> &'static SherpaAsrModel {
    by_id(DEFAULT_ASR_MODEL_ID).expect("default ASR model must exist in catalog")
}

/// Normalizes a path that may be either `<data_dir>` or `<data_dir>/speech/jenny-en-v1`
/// back to `<data_dir>` so callers in both the UI and worker resolve identical paths.
pub fn data_dir_from_root(root: &Path) -> PathBuf {
    if root.file_name().and_then(|s| s.to_str()) == Some("jenny-en-v1")
        && let Some(speech_dir) = root.parent()
        && speech_dir.file_name().and_then(|s| s.to_str()) == Some("speech")
        && let Some(data_dir) = speech_dir.parent()
    {
        return data_dir.to_path_buf();
    }
    root.to_path_buf()
}

pub fn asr_root(data_dir: &Path) -> PathBuf {
    data_dir_from_root(data_dir).join(ASR_SUBDIR)
}

pub fn model_dir(root: &Path, model: &SherpaAsrModel) -> PathBuf {
    if model.builtin_in_pack {
        let direct = root.join(pack::FINAL);
        if direct.join(model.encoder_path).is_file() {
            return direct;
        }
        let from_data = pack::location(&data_dir_from_root(root)).join(pack::FINAL);
        if from_data.join(model.encoder_path).is_file() {
            return from_data;
        }
    }
    asr_root(root).join(model.id)
}

pub fn is_installed(root: &Path, model: &SherpaAsrModel) -> bool {
    let dir = model_dir(root, model);
    if !dir.join(model.encoder_path).is_file()
        || !dir.join(model.decoder_path).is_file()
        || !dir.join(model.tokens_path).is_file()
    {
        return false;
    }
    if let Some(joiner) = model.joiner_path
        && !dir.join(joiner).is_file()
    {
        return false;
    }
    true
}

pub fn is_removable(root: &Path, model: &SherpaAsrModel) -> bool {
    !model.builtin_in_pack && asr_root(root).join(model.id).is_dir()
}

pub fn installed_models(root: &Path) -> Vec<&'static SherpaAsrModel> {
    ASR_MODELS
        .iter()
        .filter(|m| is_installed(root, m))
        .collect()
}

/// Resolves the best installed ASR model for a requested id, falling back to built-in
/// Whisper Base if the requested model is missing.
pub fn resolve_installed(root: &Path, requested_id: &str) -> Option<&'static SherpaAsrModel> {
    if let Some(m) = by_id(requested_id)
        && is_installed(root, m)
    {
        return Some(m);
    }
    let def = default_model();
    if is_installed(root, def) {
        return Some(def);
    }
    installed_models(root).into_iter().next()
}

pub fn delete_model(data_dir: &Path, model: &SherpaAsrModel) -> Result<(), String> {
    if model.builtin_in_pack {
        return Err("Built-in Whisper Base is part of the Jenny speech pack.".into());
    }
    let dir = asr_root(data_dir).join(model.id);
    if dir.is_dir() {
        std::fs::remove_dir_all(&dir)
            .map_err(|e| format!("Failed to delete {}: {e}", model.display_name))?;
    }
    Ok(())
}

struct RemoteAsrFile {
    label: String,
    url: String,
    bytes: u64,
    target: PathBuf,
}

/// Downloads a pinned high-accuracy ASR model from Hugging Face into `<data_dir>/speech/asr/<id>/`.
pub async fn download_model(
    data_dir: PathBuf,
    model: &'static SherpaAsrModel,
    progress: impl Fn(u8),
    cancel: impl Fn() -> bool,
) -> Result<(), String> {
    if is_installed(&data_dir, model) {
        progress(100);
        return Ok(());
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(1200))
        .read_timeout(Duration::from_secs(45))
        .build()
        .map_err(|e| e.to_string())?;

    let tree_url = format!(
        "https://huggingface.co/api/models/{}/tree/{}",
        model.repo, model.commit
    );
    let tree_text = client
        .get(&tree_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Failed to list speech model files: {}", e.without_url()))?
        .text()
        .await
        .map_err(|e| format!("Failed to read speech model listing: {e}"))?;

    let entries: Vec<(String, u64)> = serde_json::from_str::<serde_json::Value>(&tree_text)
        .map_err(|e| format!("Invalid speech model listing JSON: {e}"))?
        .as_array()
        .ok_or("Unexpected speech model listing response")?
        .iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            if obj.get("type")?.as_str()? != "file" {
                return None;
            }
            let path = obj.get("path")?.as_str()?.to_string();
            let size = obj.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            Some((path, size))
        })
        .collect();

    let target_dir = asr_root(&data_dir).join(model.id);
    let mut required = vec![model.encoder_path, model.decoder_path, model.tokens_path];
    if let Some(joiner) = model.joiner_path {
        required.push(joiner);
    }

    let mut plan: Vec<RemoteAsrFile> = Vec::with_capacity(required.len());
    for rel in required {
        let (_, bytes) = entries
            .iter()
            .find(|(p, _)| p == rel)
            .ok_or_else(|| format!("Required file `{rel}` missing from {}", model.repo))?;
        plan.push(RemoteAsrFile {
            label: rel.to_string(),
            url: format!(
                "https://huggingface.co/{}/resolve/{}/{}",
                model.repo, model.commit, rel
            ),
            bytes: *bytes,
            target: target_dir.join(rel),
        });
    }

    let total_bytes: u64 = plan.iter().map(|f| f.bytes).sum::<u64>().max(1);
    let mut done_bytes: u64 = 0;
    let mut last_pct: u8 = 0;

    for rf in plan {
        if cancel() {
            return Err(format!("{} download cancelled.", model.display_name));
        }
        if rf.target.is_file()
            && rf.bytes > 0
            && std::fs::metadata(&rf.target)
                .map(|m| m.len() == rf.bytes)
                .unwrap_or(false)
        {
            done_bytes = done_bytes.saturating_add(rf.bytes);
            let pct = ((done_bytes.saturating_mul(99)) / total_bytes).min(99) as u8;
            if pct > last_pct {
                last_pct = pct;
                progress(pct);
            }
            continue;
        }

        if let Some(parent) = rf.target.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("Failed to create speech model folder: {e}"))?;
        }
        let part_path = rf.target.with_extension(format!(
            "{}.part",
            rf.target
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("bin")
        ));

        let mut resp = client
            .get(&rf.url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("Download failed for {}: {}", rf.label, e.without_url()))?;
        let expected = resp.content_length().unwrap_or(rf.bytes);
        let mut out = tokio::fs::File::create(&part_path)
            .await
            .map_err(|e| format!("Failed to create {}: {e}", rf.label))?;
        let mut received: u64 = 0;

        loop {
            if cancel() {
                drop(out);
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(format!("{} download cancelled.", model.display_name));
            }
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    out.write_all(&chunk)
                        .await
                        .map_err(|e| format!("Write failed for {}: {e}", rf.label))?;
                    received = received.saturating_add(chunk.len() as u64);
                    let pct = (((done_bytes.saturating_add(received)).saturating_mul(99))
                        / total_bytes)
                        .min(99) as u8;
                    if pct > last_pct {
                        last_pct = pct;
                        progress(pct);
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    drop(out);
                    let _ = tokio::fs::remove_file(&part_path).await;
                    return Err(format!("Download interrupted for {}: {e}", rf.label));
                }
            }
        }
        out.flush()
            .await
            .map_err(|e| format!("Flush failed for {}: {e}", rf.label))?;
        drop(out);

        if expected > 0 && received != expected {
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(format!(
                "Incomplete download for {} ({received} of {expected} bytes).",
                rf.label
            ));
        }
        if rf.target.exists() {
            let _ = tokio::fs::remove_file(&rf.target).await;
        }
        tokio::fs::rename(&part_path, &rf.target)
            .await
            .map_err(|e| format!("Failed to save {}: {e}", rf.label))?;

        done_bytes = done_bytes.saturating_add(received.max(rf.bytes));
    }

    if !is_installed(&data_dir, model) {
        return Err(format!(
            "{} files are incomplete after download.",
            model.display_name
        ));
    }
    progress(100);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asr_catalog_resolves_pack_root_and_downloaded_parakeet() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let pack_root = data_dir.join(pack::PACK);
        let whisper_dir = pack_root.join(pack::FINAL);
        std::fs::create_dir_all(&whisper_dir).unwrap();
        std::fs::write(whisper_dir.join(pack::FINAL_ENCODER), b"e").unwrap();
        std::fs::write(whisper_dir.join(pack::FINAL_DECODER), b"d").unwrap();
        std::fs::write(whisper_dir.join(pack::FINAL_TOKENS), b"t").unwrap();

        assert_eq!(data_dir_from_root(&pack_root), data_dir);
        let builtin = default_model();
        assert!(is_installed(data_dir, builtin));
        assert!(is_installed(&pack_root, builtin));
        assert!(!is_removable(data_dir, builtin));

        let turbo = by_id("whisper-large-v3-turbo").unwrap();
        assert_eq!(turbo.kind, SherpaAsrKind::Whisper);
        assert_eq!(turbo.repo, "csukuangfj/sherpa-onnx-whisper-turbo");
        let parakeet = by_id("parakeet-tdt-0.6b-v2").unwrap();
        assert!(!is_installed(data_dir, parakeet));
        // Requested missing model falls back cleanly to built-in Whisper Base.
        assert_eq!(
            resolve_installed(&pack_root, parakeet.id).unwrap().id,
            DEFAULT_ASR_MODEL_ID
        );

        let pdir = asr_root(data_dir).join(parakeet.id);
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(pdir.join(parakeet.encoder_path), b"e").unwrap();
        std::fs::write(pdir.join(parakeet.decoder_path), b"d").unwrap();
        std::fs::write(pdir.join(parakeet.joiner_path.unwrap()), b"j").unwrap();
        std::fs::write(pdir.join(parakeet.tokens_path), b"t").unwrap();

        assert!(is_installed(data_dir, parakeet));
        assert!(is_installed(&pack_root, parakeet));
        assert!(is_removable(data_dir, parakeet));
        assert_eq!(
            resolve_installed(&pack_root, parakeet.id).unwrap().id,
            "parakeet-tdt-0.6b-v2"
        );

        delete_model(data_dir, parakeet).unwrap();
        assert!(!is_installed(data_dir, parakeet));
    }
}
