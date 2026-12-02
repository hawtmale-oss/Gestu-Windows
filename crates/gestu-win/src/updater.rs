use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default GitHub Releases API endpoint for Gestu Windows desktop releases.
pub const DEFAULT_GITHUB_RELEASES_API_URL: &str =
    "https://api.github.com/repos/gestu-ai/gestu-windows/releases/latest";

/// Result of checking GitHub Releases for a newer desktop version (ports Android `AppUpdateContract.kt`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub current: String,
    pub latest: String,
    pub release_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msi_asset_url: Option<String>,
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

    let msi_asset_url = payload
        .assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with(".msi"))
        .map(|a| a.browser_download_url.clone())
        .filter(|u| !u.trim().is_empty());

    let update_available = is_newer_version(&current_clean, &latest_clean);

    Ok(UpdateCheckResult {
        current: current_clean,
        latest: latest_clean,
        release_url: payload.html_url,
        msi_asset_url,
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
