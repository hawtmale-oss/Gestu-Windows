//! Public, single-file GGUF downloads. Resolve immutable revisions, stream to
//! disk and publish only a complete file with the expected size and SHA-256.
use reqwest::{Client, Url};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug)]
pub struct Model {
    pub repo: String,
    pub file: String,
    pub size: u64,
    revision: String,
    digest: String,
}

pub fn recommended() -> Model {
    Model {
        repo: "unsloth/Qwen3.5-2B-GGUF".into(),
        file: "Qwen3.5-2B-Q4_K_M.gguf".into(),
        revision: "f6d5376be1edb4d416d56da11e5397a961aca8ae".into(),
        digest: "aaf42c8b7c3cab2bf3d69c355048d4a0ee9973d48f16c731c0520ee914699223".into(),
        size: 1_280_835_840,
    }
}

fn segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 160
        && !s.starts_with('.')
        && !s.ends_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
fn hex_id(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|v| v.is_ascii_hexdigit())
}
fn single_gguf(file: &str) -> bool {
    let lower = file.to_ascii_lowercase();
    let leaf = lower.rsplit('/').next().unwrap_or_default();
    let stem = leaf.split('.').next().unwrap_or_default();
    let numbered_device = matches!(
        stem.as_bytes(),
        [b'c', b'o', b'm', b'1'..=b'9'] | [b'l', b'p', b't', b'1'..=b'9']
    );
    let shard = leaf
        .trim_end_matches(".gguf")
        .rsplit_once("-of-")
        .is_some_and(|(a, b)| {
            let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
            digits(b) && a.rsplit_once('-').is_some_and(|(_, n)| digits(n))
        });
    lower.ends_with(".gguf")
        && !shard
        && !numbered_device
        && !gestu_llm::local_llama::is_mmproj_filename(leaf)
        && file.split('/').all(segment)
        && !matches!(leaf.split('.').next(), Some("nul" | "aux" | "con" | "prn"))
}

#[derive(Debug)]
struct Query {
    repo: String,
    revision: String,
    file: Option<String>,
}
impl Query {
    fn parse(raw: &str) -> Result<Self, String> {
        let input = raw
            .trim()
            .strip_prefix("https://huggingface.co/")
            .unwrap_or(raw.trim());
        let parts = input
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .trim_end_matches('/')
            .split('/')
            .collect::<Vec<_>>();
        let invalid = "Enter owner/model or a public Hugging Face GGUF link.";
        let [owner, name, rest @ ..] = parts.as_slice() else {
            return Err(invalid.into());
        };
        if !segment(owner) || !segment(name) {
            return Err(invalid.into());
        }
        let (revision, file) = match rest {
            [] => ("main", None),
            ["tree", rev] if segment(rev) => (*rev, None),
            ["resolve" | "blob", rev, path @ ..]
                if segment(rev) && single_gguf(&path.join("/")) =>
            {
                (*rev, Some(path.join("/")))
            }
            _ => return Err(invalid.into()),
        };
        Ok(Self {
            repo: format!("{owner}/{name}"),
            revision: revision.into(),
            file,
        })
    }
}

#[derive(Deserialize)]
struct Repo {
    sha: String,
    siblings: Vec<Entry>,
}
#[derive(Deserialize)]
struct Entry {
    rfilename: String,
    lfs: Option<Lfs>,
}
#[derive(Deserialize)]
struct Lfs {
    sha256: String,
    size: u64,
}

fn variants(q: Query, repo: Repo) -> Result<Vec<Model>, String> {
    if !hex_id(&repo.sha, 40) {
        return Err("Invalid repository revision.".into());
    }
    let mut files = Vec::new();
    for f in repo.siblings {
        let Some(lfs) = f.lfs else { continue };
        if !single_gguf(&f.rfilename)
            || !hex_id(&lfs.sha256, 64)
            || lfs.size == 0
            || q.file
                .as_ref()
                .is_some_and(|requested| *requested != f.rfilename)
        {
            continue;
        }
        files.push(Model {
            repo: q.repo.clone(),
            file: f.rfilename,
            size: lfs.size,
            revision: repo.sha.clone(),
            digest: lfs.sha256.to_ascii_lowercase(),
        });
    }
    files.sort_by_key(|f| (!f.file.to_uppercase().contains("Q4_K_M"), f.size));
    if files.is_empty() {
        return Err(
            "No verified single-file GGUF models found. Try a public GGUF repository.".into(),
        );
    }
    Ok(files)
}

pub fn client() -> Result<Client, String> {
    Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(45))
        .https_only(true)
        .user_agent("Gestu-Desktop")
        .build()
        .map_err(|_| "Could not start the download client.".into())
}

pub async fn list(client: &Client, raw: &str) -> Result<Vec<Model>, String> {
    let q = Query::parse(raw)?;
    let url = format!(
        "https://huggingface.co/api/models/{}/revision/{}?blobs=true",
        q.repo, q.revision
    );
    let res = client
        .get(url)
        .send()
        .await
        .map_err(|_| "Could not reach Hugging Face.")?;
    if !res.status().is_success() {
        return Err(format!(
            "Repository unavailable (HTTP {}). Check the name and public access.",
            res.status().as_u16()
        ));
    }
    let repo = res
        .json::<Repo>()
        .await
        .map_err(|_| "Could not read the repository metadata.")?;
    variants(q, repo)
}

struct Partial(PathBuf);
impl Drop for Partial {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Model {
    pub fn path(&self, dir: &Path) -> PathBuf {
        // Keep identically named files from different revisions separate.
        dir.join("huggingface")
            .join(&self.digest[..16])
            .join(self.file.rsplit('/').next().unwrap())
    }

    fn url(&self) -> Url {
        Url::parse(&format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            self.repo, self.revision, self.file
        ))
        .unwrap()
    }

    fn verify(&self, size: u64, header: &[u8], hash: Sha256) -> Result<(), String> {
        if size != self.size || header != b"GGUF" || hex::encode(hash.finalize()) != self.digest {
            return Err(
                "The file failed GGUF size or checksum verification. No model was loaded.".into(),
            );
        }
        Ok(())
    }

    pub async fn download(
        &self,
        client: &Client,
        dir: &Path,
        allow_network: bool,
        mut progress: impl FnMut(u64),
    ) -> Result<PathBuf, String> {
        let dest = self.path(dir);
        let io = |e: std::io::Error| format!("Cannot save the local model. {e}");
        tokio::fs::create_dir_all(dest.parent().unwrap())
            .await
            .map_err(io)?;
        let mut hash = Sha256::new();
        let mut header = Vec::new();
        let mut size = 0;
        let mut last = Instant::now();
        let mut accumulate = |bytes: &[u8]| -> Result<(), String> {
            size += bytes.len() as u64;
            if size > self.size {
                return Err("Model exceeded its published size.".into());
            }
            header.extend_from_slice(&bytes[..bytes.len().min(4 - header.len())]);
            hash.update(bytes);
            if last.elapsed() >= Duration::from_millis(180) {
                progress(size);
                last = Instant::now();
            }
            Ok(())
        };
        if dest.try_exists().map_err(io)? {
            let mut existing = tokio::fs::File::open(&dest).await.map_err(io)?;
            let mut block = vec![0; 256 * 1024];
            loop {
                let n = existing.read(&mut block).await.map_err(io)?;
                if n == 0 {
                    break;
                }
                accumulate(&block[..n])?;
            }
            if self.verify(size, &header, hash).is_ok() {
                return Ok(dest);
            }
            drop(existing);
            let rejected = dest.with_extension(format!("{}.invalid", uuid::Uuid::new_v4()));
            tokio::fs::rename(&dest, rejected).await.map_err(io)?;
            return Err("The cached file was incomplete or damaged. It has been set aside. Click Download again to replace it.".into());
        }
        if !allow_network {
            return Err("Cached model not found. Choose Download to fetch it.".into());
        }
        let mut response = client
            .get(self.url())
            .send()
            .await
            .map_err(|_| "Could not connect to the model host.")?;
        if !response.status().is_success() {
            return Err(format!(
                "Download unavailable (HTTP {}).",
                response.status().as_u16()
            ));
        }
        let tmp = Partial(dest.with_extension(format!("{}.part", uuid::Uuid::new_v4())));
        let f = tokio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp.0)
            .await
            .map_err(io)?;
        let mut writer = tokio::io::BufWriter::with_capacity(256 * 1024, f);
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "Download interrupted. Try again.")?
        {
            accumulate(&chunk)?;
            writer.write_all(&chunk).await.map_err(io)?;
        }
        writer.flush().await.map_err(io)?;
        drop(writer);
        self.verify(size, &header, hash)?;
        // Same directory, no clobber if another process created a file meanwhile.
        tokio::fs::hard_link(&tmp.0, &dest).await.map_err(io)?;
        Ok(dest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn public_links_only_and_no_shards_or_projectors() {
        let q = Query::parse(
            "https://huggingface.co/User/Model/blob/main/Q4_K_M/Small.gguf?download=true",
        )
        .unwrap();
        assert_eq!(q.file.as_deref(), Some("Q4_K_M/Small.gguf"));
        for s in [
            "https://evil.test/a/b",
            "a/../blob/main/x.gguf",
            "a/b/resolve/main/../x.gguf",
            "a/b/blob/main/x-00001-of-00002.gguf",
            "a/b/blob/main/mmproj-F16.gguf",
            "a/b/resolve/main/c:x.gguf",
        ] {
            assert!(Query::parse(s).is_err(), "{s}");
        }
    }
    #[test]
    fn reject_incomplete_or_corrupt_weights() {
        let mut m = recommended();
        m.size = 5;
        let mut hash = Sha256::new();
        hash.update(b"GGUF1");
        m.digest = hex::encode(hash.clone().finalize());
        assert!(m.verify(5, b"GGUF", hash.clone()).is_ok());
        assert!(m.verify(4, b"GGUF", hash.clone()).is_err());
        assert!(m.verify(5, b"html", hash).is_err());
        assert!(m.verify(5, b"GGUF", Sha256::new()).is_err());
    }
    #[tokio::test]
    #[ignore = "downloads a public GGUF to an isolated directory"]
    async fn live_download() {
        let tmp = std::env::var("GESTU_HF_TEST_DIR").unwrap();
        let dir = Path::new(&tmp);
        assert!(dir.ends_with("hf-download-test"));
        let client = client().unwrap();
        let preset = recommended();
        let models = list(&client, &preset.repo).await.unwrap();
        assert!(
            models
                .iter()
                .any(|m| m.digest == preset.digest && m.file == preset.file)
        );
        let p = preset.download(&client, dir, true, |_| {}).await.unwrap();
        assert_eq!(p.metadata().unwrap().len(), preset.size);
        assert_eq!(
            preset.download(&client, dir, false, |_| {}).await.unwrap(),
            p
        );
    }
}
