//! Local disk storage and pinned Hugging Face downloader for Sherpa-ONNX neural voices.
//!
//! Layout under `<data_dir>`:
//! - `speech/jenny-en-v1/vits-piper-en_GB-jenny_dioco-medium/` — bundled Jenny pack (shared with ASR)
//! - `speech/voices/espeak-ng-data/` — shared eSpeak data across all downloaded voices
//! - `speech/voices/<voice_id>/` — per-voice ONNX model, tokens.txt, voices.bin / vocoder.onnx

use crate::catalog::{FREE_VOICE_ID, SherpaVoice, VOICES};
use crate::pack;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub const VOICES_SUBDIR: &str = "speech/voices";

/// Root directory holding additional downloaded Sherpa-ONNX voices (`<data_dir>/speech/voices`).
pub fn voices_root(data_dir: &Path) -> PathBuf {
    data_dir.join(VOICES_SUBDIR)
}

/// Directory holding one voice's files. For Jenny, transparently reuses the installed
/// `speech/jenny-en-v1/vits-piper-en_GB-jenny_dioco-medium` pack if present.
pub fn voice_dir(data_dir: &Path, voice: &SherpaVoice) -> PathBuf {
    let custom = voices_root(data_dir).join(voice.id);
    if voice.id == FREE_VOICE_ID {
        let pack_jenny = pack::location(data_dir).join(pack::JENNY);
        if pack_jenny.join(voice.model_path).is_file() {
            return pack_jenny;
        }
    }
    custom
}

/// Resolves the shared `espeak-ng-data` directory:
/// 1. `<data_dir>/speech/voices/espeak-ng-data` if installed
/// 2. `<pack_location>/vits-piper-en_GB-jenny_dioco-medium/espeak-ng-data` (reused from Jenny!)
pub fn shared_espeak_dir(data_dir: &Path) -> Option<PathBuf> {
    let voices_espeak = voices_root(data_dir).join("espeak-ng-data");
    if voices_espeak.join("phondata").is_file() {
        return Some(voices_espeak);
    }
    let pack_espeak = pack::location(data_dir)
        .join(pack::JENNY)
        .join("espeak-ng-data");
    if pack_espeak.join("phondata").is_file() {
        return Some(pack_espeak);
    }
    None
}

pub fn model_file(data_dir: &Path, voice: &SherpaVoice) -> PathBuf {
    voice_dir(data_dir, voice).join(voice.model_path)
}

pub fn tokens_file(data_dir: &Path, voice: &SherpaVoice) -> PathBuf {
    voice_dir(data_dir, voice).join(voice.tokens_path)
}

pub fn extra_file(data_dir: &Path, voice: &SherpaVoice, rel: &str) -> PathBuf {
    voice_dir(data_dir, voice).join(rel)
}

pub fn vocoder_file(data_dir: &Path, voice: &SherpaVoice) -> PathBuf {
    voice_dir(data_dir, voice).join("vocoder.onnx")
}

/// Returns `true` when every file required by `voice` is present on disk.
pub fn is_installed(data_dir: &Path, voice: &SherpaVoice) -> bool {
    if !model_file(data_dir, voice).is_file() || !tokens_file(data_dir, voice).is_file() {
        return false;
    }
    if voice.data_dir.is_some() && shared_espeak_dir(data_dir).is_none() {
        return false;
    }
    if voice
        .extra_files
        .iter()
        .any(|f| !extra_file(data_dir, voice, f).is_file())
    {
        return false;
    }
    if voice
        .lexicon_paths
        .iter()
        .any(|f| !extra_file(data_dir, voice, f).is_file())
    {
        return false;
    }
    if voice.vocoder.is_some() && !vocoder_file(data_dir, voice).is_file() {
        return false;
    }
    true
}

/// Returns all installed catalog voices in catalog display order.
pub fn installed_voices(data_dir: &Path) -> Vec<&'static SherpaVoice> {
    VOICES
        .iter()
        .filter(|v| is_installed(data_dir, v))
        .collect()
}

/// True when `voice` can be deleted independently (i.e. lives in `speech/voices/<id>`, not
/// inside the bundled `jenny-en-v1` ASR+TTS pack).
pub fn is_removable(data_dir: &Path, voice: &SherpaVoice) -> bool {
    voices_root(data_dir).join(voice.id).is_dir()
}

/// Deletes a downloaded voice from `<data_dir>/speech/voices/<id>`.
pub fn delete_voice(data_dir: &Path, voice: &SherpaVoice) -> Result<(), String> {
    let dir = voices_root(data_dir).join(voice.id);
    if dir.is_dir() {
        std::fs::remove_dir_all(&dir)
            .map_err(|e| format!("Failed to delete {}: {e}", voice.display_name))?;
    }
    Ok(())
}

struct RemoteFile {
    label: String,
    url: String,
    bytes: u64,
    target: PathBuf,
}

/// Downloads a catalog voice from its pinned Hugging Face commit (plus vocoder for Matcha).
/// Reuses existing shared `espeak-ng-data` if already installed so additional voices only fetch
/// their own model + tokens (+ `voices.bin` for Kokoro / `vocoder.onnx` for Matcha).
pub async fn download_voice(
    data_dir: PathBuf,
    voice: &'static SherpaVoice,
    progress: impl Fn(u8),
    cancel: impl Fn() -> bool,
) -> Result<(), String> {
    if is_installed(&data_dir, voice) {
        progress(100);
        return Ok(());
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(900))
        .read_timeout(Duration::from_secs(45))
        .build()
        .map_err(|e| e.to_string())?;

    let tree_url = format!(
        "https://huggingface.co/api/models/{}/tree/{}?recursive=true",
        voice.repo, voice.commit
    );
    let tree_text = client
        .get(&tree_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Failed to list voice files: {}", e.without_url()))?
        .text()
        .await
        .map_err(|e| format!("Failed to read voice listing: {e}"))?;

    let entries: Vec<(String, u64)> = serde_json::from_str::<serde_json::Value>(&tree_text)
        .map_err(|e| format!("Invalid voice listing JSON: {e}"))?
        .as_array()
        .ok_or("Unexpected voice listing response")?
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

    let voice_dir_target = voices_root(&data_dir).join(voice.id);
    let resolve_url = |rel: &str| {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            voice.repo, voice.commit, rel
        )
    };

    let mut plan: Vec<RemoteFile> = Vec::new();
    let mut add_single = |rel: &str, target: PathBuf| -> Result<(), String> {
        let (_, bytes) = entries
            .iter()
            .find(|(p, _)| p == rel)
            .ok_or_else(|| format!("Required file `{rel}` missing from {}", voice.repo))?;
        plan.push(RemoteFile {
            label: rel.to_string(),
            url: resolve_url(rel),
            bytes: *bytes,
            target,
        });
        Ok(())
    };

    add_single(voice.model_path, voice_dir_target.join(voice.model_path))?;
    add_single(voice.tokens_path, voice_dir_target.join(voice.tokens_path))?;
    for extra in voice.extra_files.iter().chain(voice.lexicon_paths.iter()) {
        add_single(extra, voice_dir_target.join(extra))?;
    }

    // Only download shared `espeak-ng-data` if not already present (e.g. from Jenny or another voice).
    if let Some(espeak_prefix) = voice.data_dir
        && shared_espeak_dir(&data_dir).is_none()
    {
        let espeak_target_root = voices_root(&data_dir).join("espeak-ng-data");
        let prefix_slash = format!("{espeak_prefix}/");
        for (path, size) in &entries {
            if let Some(rel) = path.strip_prefix(&prefix_slash) {
                plan.push(RemoteFile {
                    label: path.clone(),
                    url: resolve_url(path),
                    bytes: *size,
                    target: espeak_target_root.join(rel),
                });
            }
        }
    }

    if let Some(vocoder) = voice.vocoder {
        plan.push(RemoteFile {
            label: "vocoder.onnx".to_string(),
            url: vocoder.url.to_string(),
            bytes: vocoder.bytes,
            target: voice_dir_target.join("vocoder.onnx"),
        });
    }

    let total_bytes: u64 = plan.iter().map(|f| f.bytes).sum::<u64>().max(1);
    let mut done_bytes: u64 = 0;
    let mut last_pct: u8 = 0;

    for rf in plan {
        if cancel() {
            return Err(format!("{} download cancelled.", voice.display_name));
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
                .map_err(|e| format!("Failed to create voice folder: {e}"))?;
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
                return Err(format!("{} download cancelled.", voice.display_name));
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

    if !is_installed(&data_dir, voice) {
        return Err(format!(
            "{} files are incomplete after download.",
            voice.display_name
        ));
    }
    progress(100);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::by_id;

    #[test]
    fn store_reuses_jenny_pack_espeak_for_additional_voices() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        // Simulate Jenny installed inside speech/jenny-en-v1/vits-piper-en_GB-jenny_dioco-medium
        let jenny_dir = data_dir.join(pack::PACK).join(pack::JENNY);
        std::fs::create_dir_all(jenny_dir.join("espeak-ng-data")).unwrap();
        std::fs::write(jenny_dir.join("en_GB-jenny_dioco-medium.onnx"), b"m").unwrap();
        std::fs::write(jenny_dir.join("tokens.txt"), b"t").unwrap();
        std::fs::write(jenny_dir.join("espeak-ng-data/phondata"), b"p").unwrap();

        let jenny = by_id(FREE_VOICE_ID).unwrap();
        assert!(is_installed(data_dir, jenny));
        assert!(shared_espeak_dir(data_dir).is_some());

        // Simulate Ryan downloaded into speech/voices/vits-piper-en_US-ryan-medium without its own espeak copy
        let ryan = by_id("vits-piper-en_US-ryan-medium").unwrap();
        assert!(!is_installed(data_dir, ryan));
        let ryan_dir = voices_root(data_dir).join(ryan.id);
        std::fs::create_dir_all(&ryan_dir).unwrap();
        std::fs::write(ryan_dir.join(ryan.model_path), b"m").unwrap();
        std::fs::write(ryan_dir.join(ryan.tokens_path), b"t").unwrap();
        assert!(is_installed(data_dir, ryan));
        assert!(is_removable(data_dir, ryan));
        assert_eq!(installed_voices(data_dir).len(), 2);

        delete_voice(data_dir, ryan).unwrap();
        assert!(!is_installed(data_dir, ryan));
        assert!(is_installed(data_dir, jenny));
    }
}
