use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default GitHub Releases API endpoint for Gestu Windows desktop releases.
pub const DEFAULT_GITHUB_RELEASES_API_URL: &str =
    "https://api.github.com/repos/hawtmale-oss/Gestu-Windows/releases/latest";

/// Result of checking GitHub Releases for a newer desktop version (ports Android `AppUpdateContract.kt`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub current: String,
    pub latest: String,
    pub release_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msi_asset_url: Option<String>,
    /// S15: SHA-256 (hex, lowercase) of the MSI asset from the GitHub
    /// API `digest` field (`sha256:<hex>`), when the release provides one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msi_sha256: Option<String>,
    pub release_notes: String,
    pub update_available: bool,
}

/// Categorized update-check failure reasons (mirrors Android `AppUpdateErrorKind`).
#[derive(Debug, Error)]
pub enum UpdateCheckError {
    #[error("Update check blocked by Total Privacy Mode")]
    PrivacyModeBlocked,

    #[error("Network error while checking for updates: {0}")]
    Network(String),

    #[error("Invalid release metadata: {0}")]
    InvalidMetadata(String),
}

/// Parsed Semantic Version (`major.minor.patch[-prerelease]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Option<String>,
}

/// Parses a semantic version string (tolerating leading `v`/`V`, optional `+build` metadata,
/// and 2-part `major.minor` shorthand).
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if stripped.is_empty() {
        return None;
    }

    // Strip optional +build metadata
    let without_build = stripped.split('+').next().unwrap_or(stripped);
    let (core, prerelease) = match without_build.split_once('-') {
        Some((c, pre)) if !pre.is_empty() => (c, Some(pre.to_string())),
        Some((c, _)) => (c, None),
        None => (without_build, None),
    };

    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let major = parts[0].parse::<u64>().ok()?;
    let minor = parts[1].parse::<u64>().ok()?;
    let patch = if parts.len() == 3 {
        parts[2].parse::<u64>().ok()?
    } else {
        0
    };

    Some(SemVer {
        major,
        minor,
        patch,
        prerelease,
    })
}

/// Returns `true` when `candidate` is strictly newer than `current` according to SemVer 2.0.0 rules.
///
/// - Compares `(major, minor, patch)` numerically.
/// - A stable release (`1.2.0`) is newer than a pre-release (`1.2.0-rc.1`).
/// - Pre-release identifiers are compared dot-by-dot numerically when both are numeric, else lexically.
/// - Returns `false` if either version string fails to parse.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(cand)) = (parse_semver(current), parse_semver(candidate)) else {
        return false;
    };

    match (cand.major, cand.minor, cand.patch).cmp(&(cur.major, cur.minor, cur.patch)) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => match (&cur.prerelease, &cand.prerelease) {
            (None, None) => false,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (Some(cur_pre), Some(cand_pre)) => {
                compare_prerelease(cand_pre, cur_pre) == std::cmp::Ordering::Greater
            }
        },
    }
}

fn compare_prerelease(a: &str, b: &str) -> std::cmp::Ordering {
    let a_parts: Vec<&str> = a.split('.').collect();
    let b_parts: Vec<&str> = b.split('.').collect();
    for (pa, pb) in a_parts.iter().zip(b_parts.iter()) {
        let ord = match (pa.parse::<u64>(), pb.parse::<u64>()) {
            (Ok(na), Ok(nb)) => na.cmp(&nb),
            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
            (Err(_), Err(_)) => pa.cmp(pb),
        };
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    a_parts.len().cmp(&b_parts.len())
}

#[derive(Debug, Deserialize)]
struct GitHubReleasePayload {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

/// Normalize a GitHub asset `digest` (`sha256:<hex>`) to lowercase hex,
/// accepting only well-formed 64-char hex digests.
fn parse_asset_digest(digest: &Option<String>) -> Option<String> {
    let raw = digest.as_deref()?.trim();
    let hex_part = raw.strip_prefix("sha256:").unwrap_or(raw);
    let lower = hex_part.trim().to_ascii_lowercase();
    if lower.len() == 64 && lower.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(lower)
    } else {
        None
    }
}

/// Parses a GitHub Releases API JSON payload into an [`UpdateCheckResult`].
pub fn parse_github_release_json(
    body: &str,
    current_version: &str,
) -> Result<UpdateCheckResult, UpdateCheckError> {
    let payload: GitHubReleasePayload = serde_json::from_str(body)
        .map_err(|e| UpdateCheckError::InvalidMetadata(format!("JSON decode error: {e}")))?;

    let latest_trimmed = payload.tag_name.trim();
    if parse_semver(latest_trimmed).is_none() {
        return Err(UpdateCheckError::InvalidMetadata(format!(
            "release tag '{}' is not a valid semantic version",
            payload.tag_name
        )));
    }
    let latest_clean = latest_trimmed
        .strip_prefix('v')
        .or_else(|| latest_trimmed.strip_prefix('V'))
        .unwrap_or(latest_trimmed)
        .to_string();

    let current_clean = current_version
        .trim()
        .strip_prefix('v')
        .or_else(|| current_version.trim().strip_prefix('V'))
        .unwrap_or(current_version.trim())
        .to_string();

    let msi_asset = payload
        .assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with(".msi"));
    // Authenticity policy: only https:// asset URLs are accepted —
    // anything else (http:, other schemes, empty) is dropped to None,
    // exactly like the previous empty filter.
    let msi_asset_url = msi_asset
        .map(|a| a.browser_download_url.clone())
        .filter(|u| u.starts_with("https://"));
    let msi_sha256 = msi_asset.and_then(|a| parse_asset_digest(&a.digest));

    let update_available = is_newer_version(&current_clean, &latest_clean);

    Ok(UpdateCheckResult {
        current: current_clean,
        latest: latest_clean,
        release_url: payload.html_url,
        msi_asset_url,
        msi_sha256,
        release_notes: payload.body.unwrap_or_default(),
        update_available,
    })
}

/// Checks GitHub Releases for a newer desktop build (intended for explicit user-initiated checks
/// when Total Privacy Mode is disabled).
pub async fn check_for_update(current_version: &str) -> Result<UpdateCheckResult, UpdateCheckError> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| UpdateCheckError::Network(e.to_string()))?;
    check_for_update_with_options(
        &client,
        DEFAULT_GITHUB_RELEASES_API_URL,
        current_version,
        false,
        true,
    )
    .await
}

/// Checks for updates respecting Total Privacy Mode:
/// - When `total_privacy_mode` is `true`, all outbound update checks are blocked with
///   [`UpdateCheckError::PrivacyModeBlocked`] so zero external network traffic leaves the machine.
/// - When `user_initiated` is `false` and `total_privacy_mode` is `true`, it likewise refuses.
pub async fn check_for_update_with_options(
    client: &reqwest::Client,
    api_url: &str,
    current_version: &str,
    total_privacy_mode: bool,
    _user_initiated: bool,
) -> Result<UpdateCheckResult, UpdateCheckError> {
    if total_privacy_mode {
        return Err(UpdateCheckError::PrivacyModeBlocked);
    }

    let resp = client
        .get(api_url)
        .header(reqwest::header::USER_AGENT, "Gestu-Windows-Updater/1.0")
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| UpdateCheckError::Network(e.to_string()))?;

    let status = resp.status();
    if !status.is_success() {
        return Err(UpdateCheckError::Network(format!(
            "GitHub Releases API returned HTTP {status}"
        )));
    }

    let body = resp
        .text()
        .await
        .map_err(|e| UpdateCheckError::Network(e.to_string()))?;

    parse_github_release_json(&body, current_version)
}

/// S15: failure modes for [`download_msi`].
#[derive(Debug, Error)]
pub enum UpdateDownloadError {
    #[error("Download failed: {0}")]
    Network(String),
    #[error("Checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("Downloaded file is incomplete")]
    Incomplete,
    #[error("Couldn't verify this download. Please try again later.")]
    UnverifiedDownload,
    #[error("Couldn't save the downloaded file: {0}")]
    Io(String),
}

/// Download `url` to `dest` (S15), streaming with SHA-256 verification
/// against `expected_sha256`. Writes to a temp sibling first
/// and renames atomically on success; mismatches delete the temp file.
/// `on_progress(downloaded_bytes, total_bytes)` fires per chunk.
///
/// Authenticity policy: a missing/blank `expected_sha256` is rejected
/// with [`UpdateDownloadError::UnverifiedDownload`] BEFORE any network
/// or file work. (Reqwest's default redirect handling is untouched;
/// the digest, not the asset host, is the authenticity anchor.)
pub async fn download_msi(
    url: &str,
    dest: &std::path::Path,
    expected_sha256: Option<&str>,
    on_progress: &(dyn Fn(u64, Option<u64>) + Send + Sync),
) -> Result<(), UpdateDownloadError> {
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;

    let expected_sha256 = expected_sha256.filter(|s| !s.trim().is_empty());
    if expected_sha256.is_none() {
        return Err(UpdateDownloadError::UnverifiedDownload);
    }

    let client = reqwest::Client::builder()
        .build()
        .map_err(|e| UpdateDownloadError::Network(e.to_string()))?;
    let mut resp = client
        .get(url)
        .header(reqwest::header::USER_AGENT, "Gestu-Windows-Updater/1.0")
        .send()
        .await
        .map_err(|e| UpdateDownloadError::Network(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(UpdateDownloadError::Network(format!(
            "download returned HTTP {}",
            resp.status()
        )));
    }
    let total = resp.content_length();
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| UpdateDownloadError::Io(e.to_string()))?;
    }
    let tmp = dest.with_extension("msi.part");
    let mut file = tokio::fs::File::create(&tmp)
        .await
        .map_err(|e| UpdateDownloadError::Io(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| UpdateDownloadError::Network(e.to_string()))?
    {
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;
        file.write_all(&chunk)
            .await
            .map_err(|e| UpdateDownloadError::Io(e.to_string()))?;
        on_progress(downloaded, total);
    }
    file.flush()
        .await
        .map_err(|e| UpdateDownloadError::Io(e.to_string()))?;
    drop(file);
    if let Some(expected) = total {
        if downloaded != expected {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(UpdateDownloadError::Incomplete);
        }
    }
    if let Some(expected_hex) = expected_sha256.filter(|s| !s.trim().is_empty()) {
        let actual = hex::encode(hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected_hex.trim()) {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(UpdateDownloadError::ChecksumMismatch {
                expected: expected_hex.trim().to_ascii_lowercase(),
                actual,
            });
        }
    }
    tokio::fs::rename(&tmp, dest)
        .await
        .map_err(|e| UpdateDownloadError::Io(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest;

    #[test]
    fn asset_digest_parsing_is_strict() {
        let good = format!("sha256:{}", "ab".repeat(32));
        assert_eq!(parse_asset_digest(&Some(good)), Some("ab".repeat(32)));
        assert_eq!(parse_asset_digest(&Some("AB".repeat(32))), Some("ab".repeat(32)));
        assert_eq!(parse_asset_digest(&Some("sha256:zz".into())), None);
        assert_eq!(parse_asset_digest(&Some("short".into())), None);
        assert_eq!(parse_asset_digest(&None), None);
    }

    fn release_json_with_asset_url(url: &str) -> String {
        format!(
            r#"{{"tag_name":"v1.2.3","html_url":"https://example.com/r","body":"notes","assets":[{{"name":"Gestu.msi","browser_download_url":"{url}","digest":"sha256:{}"}}]}}"#,
            "ab".repeat(32)
        )
    }

    #[test]
    fn msi_asset_url_requires_https() {
        let https = parse_github_release_json(
            &release_json_with_asset_url("https://example.com/Gestu.msi"),
            "0.1.0",
        )
        .expect("https asset parses");
        assert_eq!(
            https.msi_asset_url.as_deref(),
            Some("https://example.com/Gestu.msi")
        );

        for rejected in [
            "http://example.com/Gestu.msi",
            "ftp://example.com/Gestu.msi",
            "//example.com/Gestu.msi",
            "",
        ] {
            let out = parse_github_release_json(
                &release_json_with_asset_url(rejected),
                "0.1.0",
            )
            .expect("release parses");
            assert_eq!(
                out.msi_asset_url, None,
                "non-https asset URL must be dropped: {rejected:?}"
            );
        }
    }

    #[tokio::test]
    async fn download_msi_without_digest_is_rejected_before_network() {
        let dir = std::env::temp_dir().join(format!("gestu-upd-nodigest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("Gestu-unverified.msi");
        // Closed/unroutable local address: any network attempt would
        // surface as Network (or hang), never reach a server. The
        // variant assertion proves rejection happened pre-network.
        let url = "http://127.0.0.1:9/Gestu.msi";
        for digest in [None, Some(""), Some("   ")] {
            let err = download_msi(url, &dest, digest, &|_, _| {})
                .await
                .expect_err("missing/blank digest must fail");
            assert!(
                matches!(err, UpdateDownloadError::UnverifiedDownload),
                "digest {digest:?}: got {err:?}"
            );
            assert_eq!(
                err.to_string(),
                "Couldn't verify this download. Please try again later."
            );
            assert!(!dest.exists(), "no file work must happen");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn serve_once<F>(make_response: F) -> u16
    where
        F: Fn(tokio::net::TcpStream) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
            + Clone
            + Send
            + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            // Serve repeatedly (tests download twice); task leaks until
            // the test binary exits — acceptable for a loopback fixture.
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let mr = make_response.clone();
                        mr(stream).await;
                    }
                    Err(_) => break,
                }
            }
        });
        port
    }

    #[tokio::test]
    async fn download_msi_verifies_and_rejects_mismatch() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let payload: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        let expected = hex::encode(sha2::Sha256::digest(&payload));
        let payload2 = payload.clone();
        let port = serve_once(move |mut stream| {
            let payload = payload2.clone();
            Box::pin(async move {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&payload).await;
                let _ = stream.flush().await;
            })
        })
        .await;
        let dir = std::env::temp_dir().join(format!("gestu-upd-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("Gestu-test.msi");
        let url = format!("http://127.0.0.1:{port}/Gestu-test.msi");
        download_msi(&url, &dest, Some(&expected), &|_, _| {})
            .await
            .expect("verified download");
        assert_eq!(std::fs::read(&dest).unwrap(), payload);

        // Wrong checksum: error + no dest file left behind.
        let dest2 = dir.join("Gestu-bad.msi");
        let err = download_msi(&url, &dest2, Some(&"00".repeat(32)), &|_, _| {})
            .await
            .expect_err("mismatch must fail");
        assert!(matches!(err, UpdateDownloadError::ChecksumMismatch { .. }), "{err:?}");
        assert!(!dest2.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
