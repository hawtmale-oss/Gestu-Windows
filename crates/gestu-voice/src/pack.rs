//! Pinned CPU speech models. Download only on explicit user request.
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub const JENNY: &str = "vits-piper-en_GB-jenny_dioco-medium";
pub const ASR: &str = "sherpa-onnx-streaming-zipformer-en-2023-06-26";
pub const MODEL: &str = "en_GB-jenny_dioco-medium.onnx";
pub const ENCODER: &str = "encoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx";
pub const DECODER: &str = "decoder-epoch-99-avg-1-chunk-16-left-128.onnx";
pub const JOINER: &str = "joiner-epoch-99-avg-1-chunk-16-left-128.int8.onnx";
pub const PACK: &str = "speech/jenny-en-v1";
pub const FINAL: &str = "sherpa-onnx-whisper-base.en";
pub const FINAL_ENCODER: &str = "base.en-encoder.int8.onnx";
pub const FINAL_DECODER: &str = "base.en-decoder.int8.onnx";
pub const FINAL_TOKENS: &str = "base.en-tokens.txt";
const FILES: [(&str, &str, u64, &str); 8] = [
    (
        "tts-models",
        JENNY,
        67_225_842,
        "a0888024569bafbefc05a4b48ddf8419d8dbbf3205f4af37cf7c6f1a87cc20c5",
    ),
    (
        "hf",
        ENCODER,
        71083163,
        "563fde436d16cf7607cf408cd6b30909819d03162652ef389c2450ced3f45ac1",
    ),
    (
        "hf",
        DECODER,
        2092621,
        "7bf787f90b194b307e5a4ad6a34fadb4e748304c35f78a8d66358a05b13ee6ef",
    ),
    (
        "hf",
        JOINER,
        259335,
        "d944208d660d67c8d72cd2acaeac971fa5ceb8c80e76c1968148846fedd6e297",
    ),
    (
        "hf",
        "tokens.txt",
        5048,
        "49e3c2646595fd907228b3c6787069658f67b17377c60aeb8619c4551b2316fb",
    ),
    (
        "whisper",
        FINAL_ENCODER,
        29120534,
        "ef6b936f4c9b1d90a3b68634b60c4ed8576b26172b33c2535ec0e933c9edb823",
    ),
    (
        "whisper",
        FINAL_DECODER,
        130669978,
        "f7162ad6db2dbef16cfaeaa7f945b9d7dd9c1b8d472f6aca82f2273d185e4d41",
    ),
    (
        "whisper",
        FINAL_TOKENS,
        835554,
        "306cd27f03c1a714eca7108e03d66b7dc042abe8c258b44c199a7ed9838dd930",
    ),
];

pub fn ready(root: &Path) -> bool {
    let voice = root.join(JENNY);
    let asr = root.join(ASR);
    [MODEL, "tokens.txt", "espeak-ng-data/phondata"]
        .iter()
        .all(|n| voice.join(n).is_file())
        && [FINAL_ENCODER, FINAL_DECODER, FINAL_TOKENS]
            .iter()
            .all(|n| root.join(FINAL).join(n).is_file())
        && [ENCODER, DECODER, JOINER, "tokens.txt"]
            .iter()
            .all(|n| asr.join(n).is_file())
}

pub fn location(data: &Path) -> PathBuf {
    let dir = data.join(PACK);
    if dir.is_dir() {
        return dir;
    }
    if let Some(bundled) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.join(PACK)))
        && bundled.is_dir()
    {
        return bundled;
    }
    dir
}

fn unpack(root: &Path, archive: &Path, index: usize) -> Result<(), String> {
    use std::io;
    let (_, folder, size, sha) = FILES[index];
    let mut hash = Sha256::new();
    let mut f = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    if io::copy(&mut f, &mut hash).map_err(|e| e.to_string())? != size
        || hex::encode(hash.finalize()) != sha
    {
        return Err(format!("The {folder} download did not match its checksum."));
    }
    let f = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    if folder != JENNY {
        let dir = root.join(if FILES[index].0 == "whisper" {
            FINAL
        } else {
            ASR
        });
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::fs::copy(archive, dir.join(folder)).map_err(|e| e.to_string())?;
        return Ok(());
    }
    let mut tar = tar::Archive::new(bzip2::read::BzDecoder::new(f));
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().map_err(|e| e.to_string())?;
        let Ok(file) = path.strip_prefix(folder) else {
            continue;
        };
        let names: &[&str] = if folder == JENNY {
            &[MODEL, "tokens.txt"]
        } else {
            &[ENCODER, DECODER, JOINER, "tokens.txt"]
        };
        if !names.iter().any(|n| file == Path::new(n))
            && !(folder == JENNY && file.starts_with("espeak-ng-data"))
        {
            continue;
        }
        if !entry.unpack_in(root).map_err(|e| e.to_string())? {
            return Err("Unexpected voice file path".into());
        }
    }
    Ok(())
}

pub async fn install(
    root: PathBuf,
    progress: impl Fn(u8),
    cancel: impl Fn() -> bool,
) -> Result<(), String> {
    if ready(&root) {
        return Ok(());
    }
    let parent = root.parent().ok_or("Missing voice folder")?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|e| e.to_string())?;
    let staging = tempfile::Builder::new()
        .prefix("voice-")
        .tempdir_in(parent)
        .map_err(|e| e.to_string())?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(600))
        .read_timeout(Duration::from_secs(35))
        .build()
        .map_err(|e| e.to_string())?;
    let total: u64 = FILES.iter().map(|row| row.2).sum();
    let mut received = 0;
    let mut last = 0;
    for (i, (tag, folder, size, _)) in FILES.iter().enumerate() {
        if cancel() {
            return Err("Voice download cancelled.".into());
        }
        let archive = staging.path().join("model.tar.bz2");
        let mut file = tokio::fs::File::create(&archive)
            .await
            .map_err(|e| e.to_string())?;
        let url = if *tag == "whisper" {
            format!(
                "https://huggingface.co/csukuangfj/{FINAL}/resolve/59eea950fc76df2453efb57e6c0fd334548e8ffe/{folder}"
            )
        } else if *tag == "hf" {
            format!(
                "https://huggingface.co/csukuangfj/{ASR}/resolve/672fbf1b30579d6585301139bb363f42a0ad4a24/{folder}"
            )
        } else {
            format!(
                "https://github.com/k2-fsa/sherpa-onnx/releases/download/{tag}/{folder}.tar.bz2"
            )
        };
        let mut response = client
            .get(url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("Voice download failed: {}", e.without_url()))?;
        let mut count = 0;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "Voice download interrupted")?
        {
            if cancel() {
                return Err("Voice download cancelled.".into());
            }
            count += chunk.len() as u64;
            if count > *size {
                return Err("Unexpected voice archive size".into());
            }
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
            received += chunk.len() as u64;
            let pct = (received * 98 / total) as u8;
            if pct > last {
                last = pct;
                progress(pct);
            }
        }
        file.flush().await.map_err(|e| e.to_string())?;
        drop(file);
        let dest = staging.path().to_owned();
        tokio::task::spawn_blocking(move || unpack(&dest, &archive, i))
            .await
            .map_err(|e| e.to_string())??;
    }
    if cancel() {
        return Err("Voice download cancelled.".into());
    }
    if !ready(staging.path()) {
        return Err("Voice files are incomplete.".into());
    }
    tokio::fs::remove_file(staging.path().join("model.tar.bz2"))
        .await
        .map_err(|e| e.to_string())?;
    tokio::fs::rename(staging.path(), root)
        .await
        .map_err(|e| format!("Unable to save the voice pack: {e}"))?;
    progress(100);
    Ok(())
}

#[cfg(test)]
pub fn unpack_fixture(cache: &Path, root: &Path) {
    for (i, (_, folder, _, _)) in FILES.iter().enumerate() {
        let file = if i == 0 {
            cache.join(format!("{folder}.tar.bz2"))
        } else {
            cache.join(folder)
        };
        unpack(root, &file, i).unwrap();
    }
    assert!(ready(root));
}
