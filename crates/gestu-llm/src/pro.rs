use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, RwLock};

use gestu_storage::models::ServiceInstance;
use gestu_storage::settings::{
    AppSettings, KEY_FREE_MANAGED_BASE_URL, KEY_FREE_MANAGED_INSTANCE_ID, KEY_FREE_MANAGED_QUOTA,
    KEY_FREE_MANAGED_VIRTUAL_KEY, KEY_PRO_ENTITLEMENT, KEY_PRO_LICENCE_KEY,
    KEY_PRO_LIFETIME_UNLOCKED, KEY_PRO_LOCAL_LICENCE_ISSUED_AT, KEY_PRO_LOCAL_LICENCE_KEY,
    KEY_PRO_PROXY_BASE_URL, KEY_PRO_QUOTA, KEY_PRO_VIRTUAL_KEY,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use url::Url;

use crate::catalog::{ServiceDef, service_by_id};
use crate::stream::{FREE_MONTHLY_OUTPUT_TOKENS, QuotaStatus};
use crate::{read_recover, write_recover};

pub const FREE_MANAGED_INSTANCE_ID: &str = "gestu-free-managed-cloud";
/// Legacy settings key preserved so existing opted-in users stay opted into Free Gestu Cloud.
const FREE_CLOUD_OPT_IN: &str = "desktop_cloud_trial_opt_in";
pub const FREE_MANAGED_MIN_PROVISION_INTERVAL_MS: i64 = 60_000;
pub const FREE_MANAGED_MIN_REPAIR_INTERVAL_MS: i64 = 60_000;

const KEY_TOTAL_PRIVACY_MODE: &str = "total_privacy_mode";
const KEY_FREE_MANAGED_PROVISIONED_AT: &str = "free_managed_provisioned_at";
const KEY_FREE_MANAGED_EXPIRES_AT: &str = "free_managed_expires_at";
const KEY_FREE_MANAGED_LAST_ATTEMPT_AT: &str = "free_managed_last_attempt_at";
const KEY_FREE_MANAGED_LAST_ERROR: &str = "free_managed_last_error";

pub const WINDOWS_PACKAGE_NAME: &str = "app.gestu.assistant.windows";
pub const MANAGED_PROXY_BASE_URL: &str = "https://api.gestu.ca/v1";
pub const MANAGED_CHAT_COMPLETIONS_URL: &str = "https://api.gestu.ca/v1/chat/completions";
pub const ACCOUNT_BASE_URL: &str = "https://api.gestu.ca";
pub const ENTITLEMENT_BASE_URL: &str = "https://entitlements.gestu.ca";

pub const PROVISION_FREE_PATH: &str = "/api/provision-free-token";
pub const PROVISION_LICENCE_PATH: &str = "/api/provision-licence";
pub const REVOKE_KEY_PATH: &str = "/api/revoke-key";
pub const CLAIM_LICENCE_PATH: &str = "/licences/claim";
pub const REFRESH_LICENCE_PATH: &str = "/licences/refresh";
pub const RELEASE_LICENCE_PATH: &str = "/licences/release";

pub const FREE_MANAGED_MODEL_ALIAS: &str = "gestu-free-flash";
pub const LITE_MANAGED_MODEL_ALIAS: &str = "gestu-lite-flash";
pub const MANAGED_MODEL_ALIAS: &str = "gestu-pro-flash";
pub const ULTRA_MANAGED_MODEL_ALIAS: &str = "gestu-ultra";
pub const MANAGED_DISPLAY_NAME: &str = "Gestu Managed AI";
pub const ULTRA_DISPLAY_NAME: &str = "Gestu Ultra";
pub const MANAGED_SERVICE_ID: &str = "meta";
pub const PAID_MANAGED_INSTANCE_ID: &str = "gestu-paid-managed-cloud";

pub const SOVEREIGN_MODEL_ID: &str = "deepseek-flash";
pub const LICENCE_TERM_DAYS: i64 = 365;
pub const MILLIS_PER_DAY: i64 = 86_400_000;

/// Maximum active custom scheduled tasks (TIME / CRON) allowed on [`ProPlan::Free`].
/// Mirrors `FREE_CUSTOM_TASK_LIMIT` in Android/KMP `ProFeature.kt`.
pub const FREE_CUSTOM_TASK_LIMIT: usize = 2;

/// Minimum heartbeat interval (in minutes) allowed on [`ProPlan::Free`] (3 hours).
/// Mirrors `HeartbeatManager.FREE_MIN_INTERVAL_MINUTES` in Android/KMP.
pub const FREE_MIN_HEARTBEAT_INTERVAL_MINUTES: i64 = 180;

/// Paid capabilities gated across Gestu's Free / Lite / Pro tiers on Windows Desktop,
/// matching `com.gestu.app.pro.ProFeature` in the Android/KMP codebase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProFeature {
    /// Projects / Harness workspace and coding agents.
    GestuBuild,
    /// Scheduled tasks beyond [`FREE_CUSTOM_TASK_LIMIT`] (2 active TIME/CRON tasks).
    SchedulingUnlimited,
    /// Editing existing memories (reading, creating, and deleting stay Free).
    MemoryManagement,
    /// Customizing the SOUL / system prompt or promoting learnings into it.
    CustomSystemPrompt,
    /// Connecting and invoking external MCP servers.
    McpServers,
    /// Creating, installing, deleting, or running user custom skills (built-ins stay Free).
    CustomSkills,
    /// Full-access autonomous ("Turbo") mode without interactive confirmations.
    FullAccessMode,
    /// Heartbeat customization (`on_heartbeat` tasks, custom prompts, intervals < 180m, model/thinking overrides).
    HeartbeatCustomization,
    /// Exporting app settings to a backup file (importing stays Free).
    SettingsExport,
    /// Downloadable Sherpa-ONNX voices other than Jenny (Jenny & Windows TTS stay Free).
    PremiumVoices,
}

impl ProFeature {
    /// The lowest [`ProPlan`] tier that unlocks this feature.
    pub fn minimum_plan(self) -> ProPlan {
        match self {
            Self::MemoryManagement | Self::CustomSystemPrompt | Self::SchedulingUnlimited => {
                ProPlan::Lite
            }
            Self::GestuBuild
            | Self::McpServers
            | Self::CustomSkills
            | Self::FullAccessMode
            | Self::HeartbeatCustomization
            | Self::SettingsExport
            | Self::PremiumVoices => ProPlan::Pro,
        }
    }

    /// Human-readable display name for lock banners and tool error messages.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::GestuBuild => "Projects & Coding Agents",
            Self::SchedulingUnlimited => "Unlimited Scheduled Tasks",
            Self::MemoryManagement => "Memory Editing",
            Self::CustomSystemPrompt => "Custom System Prompt (SOUL)",
            Self::McpServers => "MCP Servers",
            Self::CustomSkills => "Custom Skills",
            Self::FullAccessMode => "Full-Access Mode (Turbo)",
            Self::HeartbeatCustomization => "Heartbeat Customization",
            Self::SettingsExport => "Settings Export",
            Self::PremiumVoices => "Premium Neural Voices",
        }
    }

    /// Concise tier label shown in upgrade prompts.
    pub fn required_tier_label(self) -> &'static str {
        match self.minimum_plan() {
            ProPlan::Lite => "Gestu Lite or Pro",
            ProPlan::Pro | ProPlan::Ultra | ProPlan::Unlock => "Gestu Pro",
            ProPlan::Free => "Free",
        }
    }

    /// Standard upgrade message returned by blocked tools and UI actions.
    pub fn locked_message(self) -> String {
        format!(
            "{} requires {}. Activate a licence or upgrade in Settings → Account.",
            self.display_name(),
            self.required_tier_label(),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ProPlan {
    #[default]
    Free,
    Unlock,
    Lite,
    Pro,
    Ultra,
}

impl ProPlan {
    /// Feature-unlock tier rank (`Free = 0`, `Lite = 1`, `Unlock | Pro = 2`, `Ultra = 3`).
    /// Mirrors Kotlin's `FeatureEntitlement.effectivePlan` where one-time Lifetime Unlock
    /// grants full Pro feature access and Ultra unlocks everything on top.
    pub fn feature_rank(self) -> u8 {
        match self {
            Self::Free => 0,
            Self::Lite => 1,
            Self::Unlock | Self::Pro => 2,
            Self::Ultra => 3,
        }
    }

    pub fn is_paid(self) -> bool {
        self.feature_rank() > 0
    }

    pub fn model_alias(self) -> &'static str {
        match self {
            Self::Free | Self::Unlock => FREE_MANAGED_MODEL_ALIAS,
            Self::Lite => LITE_MANAGED_MODEL_ALIAS,
            Self::Pro => MANAGED_MODEL_ALIAS,
            Self::Ultra => ULTRA_MANAGED_MODEL_ALIAS,
        }
    }

    pub fn from_product_or_plan(plan: &str, product_id: &str) -> Self {
        let lp = plan.trim().to_ascii_lowercase();
        let lprod = product_id.trim().to_ascii_lowercase();
        if matches!(
            lp.as_str(),
            "gestu_pro_lifetime" | "lifetime" | "pro_lifetime"
        ) || lprod == "gestu_pro_lifetime"
        {
            Self::Unlock
        } else if matches!(
            lp.as_str(),
            "ultra"
                | "gestu_ultra_monthly"
                | "gestu_ultra_yearly"
                | "gestu-ultra-monthly"
                | "gestu-ultra-yearly"
                | "ultra_monthly"
                | "ultra_yearly"
                | "ultra-monthly"
                | "ultra-yearly"
                | "ultra_annual"
                | "gestu_ultra_licence"
        ) || lprod.contains("ultra")
        {
            Self::Ultra
        } else if matches!(lp.as_str(), "lite" | "gestu_lite_monthly") || lprod.contains("lite") {
            Self::Lite
        } else if matches!(
            lp.as_str(),
            "pro" | "gestu_pro_monthly" | "gestu_pro_yearly"
        ) || lp == "business"
            || lprod.contains("pro")
            || lprod == "gestu_business"
            || lprod == "gestu_pro_licence"
        {
            Self::Pro
        } else {
            Self::Free
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProEntitlement {
    #[serde(default)]
    pub allowed: bool,
    #[serde(default)]
    pub plan: ProPlan,
    #[serde(default)]
    pub product_id: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub expires_at_epoch_ms: Option<i64>,
    /// Payment-retry grace cutoff (epoch millis) for `past_due` / `grace` subscriptions.
    /// Never applied to `canceled` subscriptions, which expire strictly at `expires_at_epoch_ms`.
    #[serde(default)]
    pub grace_period_ends_at_epoch_ms: Option<i64>,
    #[serde(default)]
    pub licence_id: String,
    #[serde(default)]
    pub devices_used: i32,
    #[serde(default)]
    pub device_limit: i32,
}

impl ProEntitlement {
    fn normalized_status(&self) -> String {
        self.status.trim().to_ascii_lowercase()
    }

    /// Whether this entitlement grants access at `now_epoch_ms`.
    ///
    /// - Hard non-granting statuses (`expired`, `revoked`, `suspended`, `on_hold`, `none`, etc.)
    ///   always fail closed even if `allowed` was previously stored as `true`.
    /// - `active` (or empty legacy status) and `canceled`/`cancelled` strictly expire when
    ///   `now_epoch_ms >= expires_at_epoch_ms`; `canceled` never inherits a grace window.
    /// - `past_due` / `grace` expire at `grace_period_ends_at_epoch_ms` (falling back to
    ///   `expires_at_epoch_ms`).
    /// - One-time Lifetime `ProPlan::Unlock` stays active unless revoked or expired by status.
    pub fn is_allowed_at(&self, now_epoch_ms: i64) -> bool {
        if !self.allowed {
            return false;
        }
        let status = self.normalized_status();
        match status.as_str() {
            "" | "active" => {
                if self.plan == ProPlan::Unlock {
                    return true;
                }
                !self
                    .expires_at_epoch_ms
                    .filter(|&exp| exp > 0)
                    .is_some_and(|exp| now_epoch_ms >= exp)
            }
            "canceled" | "cancelled" => !self
                .expires_at_epoch_ms
                .filter(|&exp| exp > 0)
                .is_some_and(|exp| now_epoch_ms >= exp),
            "past_due" | "grace" => {
                let deadline = self
                    .grace_period_ends_at_epoch_ms
                    .filter(|&g| g > 0)
                    .or_else(|| self.expires_at_epoch_ms.filter(|&exp| exp > 0));
                !deadline.is_some_and(|d| now_epoch_ms >= d)
            }
            _ => false,
        }
    }

    /// Whether this entitlement is expired at `now_epoch_ms` (either explicitly marked
    /// `"expired"` or past its local clock cutoff).
    pub fn is_expired_at(&self, now_epoch_ms: i64) -> bool {
        let status = self.normalized_status();
        if status == "expired" {
            return true;
        }
        if !self.allowed {
            return false;
        }
        match status.as_str() {
            "" | "active" => {
                self.plan != ProPlan::Unlock
                    && self
                        .expires_at_epoch_ms
                        .filter(|&exp| exp > 0)
                        .is_some_and(|exp| now_epoch_ms >= exp)
            }
            "canceled" | "cancelled" => self
                .expires_at_epoch_ms
                .filter(|&exp| exp > 0)
                .is_some_and(|exp| now_epoch_ms >= exp),
            "past_due" | "grace" => {
                let deadline = self
                    .grace_period_ends_at_epoch_ms
                    .filter(|&g| g > 0)
                    .or_else(|| self.expires_at_epoch_ms.filter(|&exp| exp > 0));
                deadline.is_some_and(|d| now_epoch_ms >= d)
            }
            _ => false,
        }
    }

    /// Returns a clock-evaluated entitlement snapshot at `now_epoch_ms`.
    /// Disallowed entitlements fall back to `allowed = false` and `plan = ProPlan::Free`,
    /// transitioning `status` to `"expired"` when expired by the local clock.
    pub fn effective_at(&self, now_epoch_ms: i64) -> Self {
        if self.is_allowed_at(now_epoch_ms) {
            return self.clone();
        }
        let mut out = self.clone();
        out.allowed = false;
        out.plan = ProPlan::Free;
        if self.is_expired_at(now_epoch_ms) {
            out.status = "expired".to_string();
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LicenceStatus {
    None,
    Active,
    Expired,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalLicenceState {
    pub key: String,
    pub issued_at_epoch_ms: Option<i64>,
    pub expires_at_epoch_ms: Option<i64>,
    pub status: LicenceStatus,
}

impl LocalLicenceState {
    pub fn is_active(&self) -> bool {
        self.status == LicenceStatus::Active
    }

    pub fn days_remaining(&self, now_epoch_ms: i64) -> i64 {
        let Some(exp) = self.expires_at_epoch_ms else {
            return 0;
        };
        let rem = exp - now_epoch_ms;
        if rem <= 0 {
            0
        } else {
            (rem + MILLIS_PER_DAY - 1) / MILLIS_PER_DAY
        }
    }
}

pub fn looks_like_deepseek_key(key: &str) -> bool {
    let trimmed = key.trim();
    trimmed.starts_with("sk-") && trimmed.len() >= 20 && !trimmed.contains(char::is_whitespace)
}

pub fn is_gestu_activation_code(raw: &str) -> bool {
    let up = raw.trim().to_ascii_uppercase();
    if up.starts_with("GESTU-MIX-") && up.contains('.') {
        return true;
    }
    let parts: Vec<&str> = up.split('-').collect();
    parts.len() == 5
        && parts[0] == "GESTU"
        && parts[1..]
            .iter()
            .all(|p| p.len() == 5 && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

pub fn is_managed_gateway_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw.trim()) else {
        return false;
    };
    if url.scheme() != "https" {
        return false;
    }
    matches!(url.host_str(), Some("api.gestu.ca"))
}

pub fn sanitize_proxy_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if is_managed_gateway_url(trimmed) {
        trimmed.to_string()
    } else {
        MANAGED_PROXY_BASE_URL.to_string()
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LicenceRequest<'a> {
    licence: &'a str,
    package_name: &'a str,
    device_id: &'a str,
    app_version: &'a str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FreeTokenRequest<'a> {
    device_id: &'a str,
    package_name: &'a str,
    app_version: &'a str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LicenceRefreshRequest<'a> {
    licence_token: &'a str,
    device_id: &'a str,
    package_name: &'a str,
    app_version: &'a str,
    need_key: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LicenceReleaseRequest<'a> {
    licence_token: &'a str,
    device_id: &'a str,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvisionResponse {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub virtual_key: String,
    #[serde(default)]
    pub proxy_base_url: String,
    #[serde(default)]
    pub expires_at: i64,
    #[serde(default)]
    pub licence_token: String,
    #[serde(default)]
    pub licence_id: String,
    #[serde(default)]
    pub plan: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub period_end: i64,
    #[serde(default)]
    pub not_after: i64,
    #[serde(default, rename = "not_after")]
    pub not_after_snake: i64,
    #[serde(default)]
    pub quota_period: String,
    #[serde(default)]
    pub quota_used: i64,
    #[serde(default)]
    pub quota_limit: i64,
    #[serde(default)]
    pub quota_renews_at: i64,
    #[serde(default)]
    pub quota_mode: String,
    #[serde(default)]
    pub devices_used: i32,
    #[serde(default)]
    pub device_limit: i32,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone)]
pub enum ProvisionOutcome {
    Provisioned(Box<ProvisionedPayload>),
    Denied { reason: String, message: String },
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct ProvisionedPayload {
    pub virtual_key: String,
    pub proxy_base_url: String,
    pub expires_at_epoch_ms: Option<i64>,
    pub grace_period_ends_at_epoch_ms: Option<i64>,
    pub licence_token: String,
    pub licence_id: String,
    pub plan: String,
    pub status: String,
    pub quota_period: String,
    pub quota_used: Option<i64>,
    pub quota_limit: Option<i64>,
    pub quota_renews_at_epoch_ms: Option<i64>,
    pub quota_mode: String,
    pub devices_used: i32,
    pub device_limit: i32,
}

impl From<ProvisionResponse> for ProvisionedPayload {
    fn from(r: ProvisionResponse) -> Self {
        let expires_at_epoch_ms = (r.period_end > 0)
            .then_some(r.period_end)
            .or_else(|| (r.expires_at > 0).then_some(r.expires_at));
        let status_lower = r.status.trim().to_ascii_lowercase();
        let effective_not_after = if r.not_after > 0 {
            r.not_after
        } else {
            r.not_after_snake
        };
        let grace_period_ends_at_epoch_ms = if matches!(status_lower.as_str(), "past_due" | "grace")
        {
            (effective_not_after > 0).then_some(effective_not_after)
        } else {
            None
        };
        Self {
            virtual_key: r.virtual_key,
            proxy_base_url: sanitize_proxy_base_url(&r.proxy_base_url),
            expires_at_epoch_ms,
            grace_period_ends_at_epoch_ms,
            licence_token: r.licence_token,
            licence_id: r.licence_id,
            plan: r.plan,
            status: r.status,
            quota_period: r.quota_period,
            quota_used: (r.quota_used >= 0).then_some(r.quota_used),
            quota_limit: (r.quota_limit > 0).then_some(r.quota_limit),
            quota_renews_at_epoch_ms: (r.quota_renews_at > 0).then_some(r.quota_renews_at),
            quota_mode: r.quota_mode,
            devices_used: r.devices_used,
            device_limit: r.device_limit,
        }
    }
}

#[derive(Clone)]
pub struct ProKeyProvisioner {
    client: Client,
    account_base_url: String,
    entitlement_base_url: String,
    app_version: String,
    total_privacy: Arc<AtomicBool>,
}

impl ProKeyProvisioner {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            account_base_url: ACCOUNT_BASE_URL.to_string(),
            entitlement_base_url: ENTITLEMENT_BASE_URL.to_string(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            total_privacy: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_endpoints(
        client: Client,
        account_base_url: impl Into<String>,
        entitlement_base_url: impl Into<String>,
    ) -> Self {
        Self {
            client,
            account_base_url: account_base_url.into().trim_end_matches('/').to_string(),
            entitlement_base_url: entitlement_base_url
                .into()
                .trim_end_matches('/')
                .to_string(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            total_privacy: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_total_privacy(self, enabled: bool) -> Self {
        self.total_privacy.store(enabled, Ordering::SeqCst);
        self
    }

    pub fn set_total_privacy(&self, enabled: bool) {
        self.total_privacy.store(enabled, Ordering::SeqCst);
    }

    pub fn is_total_privacy(&self) -> bool {
        self.total_privacy.load(Ordering::SeqCst)
    }

    fn privacy_denied() -> ProvisionOutcome {
        ProvisionOutcome::Denied {
            reason: "blocked_privacy".to_string(),
            message: "Total Privacy Mode is enabled; outbound cloud provisioning is blocked."
                .to_string(),
        }
    }

    pub async fn claim_licence(&self, code: &str, device_id: &str) -> ProvisionOutcome {
        if self.is_total_privacy() {
            return Self::privacy_denied();
        }
        if code.trim().is_empty() {
            return ProvisionOutcome::Denied {
                reason: "invalid_token".to_string(),
                message: "Activation code is empty".to_string(),
            };
        }
        let body = LicenceRequest {
            licence: code.trim(),
            package_name: WINDOWS_PACKAGE_NAME,
            device_id,
            app_version: &self.app_version,
        };
        self.post_provision(
            &format!("{}{CLAIM_LICENCE_PATH}", self.entitlement_base_url),
            &body,
            true,
            true,
        )
        .await
    }

    pub async fn provision_b2b_licence(&self, licence: &str, device_id: &str) -> ProvisionOutcome {
        if self.is_total_privacy() {
            return Self::privacy_denied();
        }
        if licence.trim().is_empty() {
            return ProvisionOutcome::Denied {
                reason: "not_verified".to_string(),
                message: "Licence key is empty".to_string(),
            };
        }
        let body = LicenceRequest {
            licence: licence.trim(),
            package_name: WINDOWS_PACKAGE_NAME,
            device_id,
            app_version: &self.app_version,
        };
        self.post_provision(
            &format!("{}{PROVISION_LICENCE_PATH}", self.account_base_url),
            &body,
            true,
            false,
        )
        .await
    }

    pub async fn provision_free_token(&self, device_id: &str) -> ProvisionOutcome {
        if self.is_total_privacy() {
            return Self::privacy_denied();
        }
        if device_id.trim().is_empty() {
            return ProvisionOutcome::Denied {
                reason: "invalid_token".to_string(),
                message: "Device id missing".to_string(),
            };
        }
        let body = FreeTokenRequest {
            device_id: device_id.trim(),
            package_name: WINDOWS_PACKAGE_NAME,
            app_version: &self.app_version,
        };
        self.post_provision(
            &format!("{}{PROVISION_FREE_PATH}", self.account_base_url),
            &body,
            true,
            false,
        )
        .await
    }

    pub async fn refresh_licence(
        &self,
        licence_token: &str,
        device_id: &str,
        need_key: bool,
    ) -> ProvisionOutcome {
        if self.is_total_privacy() {
            return Self::privacy_denied();
        }
        if licence_token.trim().is_empty() {
            return ProvisionOutcome::Denied {
                reason: "invalid_token".to_string(),
                message: "Missing seat token".to_string(),
            };
        }
        let body = LicenceRefreshRequest {
            licence_token: licence_token.trim(),
            device_id,
            package_name: WINDOWS_PACKAGE_NAME,
            app_version: &self.app_version,
            need_key,
        };
        self.post_provision(
            &format!("{}{REFRESH_LICENCE_PATH}", self.entitlement_base_url),
            &body,
            need_key,
            false,
        )
        .await
    }

    pub async fn release_licence(&self, licence_token: &str, device_id: &str) {
        if self.is_total_privacy() || licence_token.trim().is_empty() {
            return;
        }
        let body = LicenceReleaseRequest {
            licence_token: licence_token.trim(),
            device_id,
        };
        let _ = self
            .client
            .post(format!(
                "{}{RELEASE_LICENCE_PATH}",
                self.entitlement_base_url
            ))
            .json(&body)
            .send()
            .await;
    }

    pub async fn revoke_virtual_key(&self, virtual_key: &str) {
        if self.is_total_privacy() || virtual_key.trim().is_empty() {
            return;
        }
        let _ = self
            .client
            .post(format!("{}{REVOKE_KEY_PATH}", self.account_base_url))
            .header("X-Gestu-Subscription", virtual_key.trim())
            .send()
            .await;
    }

    async fn post_provision<T: Serialize>(
        &self,
        url: &str,
        body: &T,
        require_virtual_key: bool,
        require_licence_token: bool,
    ) -> ProvisionOutcome {
        let resp = match self.client.post(url).json(body).send().await {
            Ok(r) => r,
            Err(err) => return ProvisionOutcome::Failed(err.to_string()),
        };
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            if let Ok(decoded) = serde_json::from_str::<ProvisionResponse>(&text) {
                let detail = if decoded.message.trim().is_empty() {
                    decoded.reason
                } else {
                    decoded.message
                };
                if !detail.is_empty() {
                    return ProvisionOutcome::Failed(detail);
                }
            }
            return ProvisionOutcome::Failed(format!("Provision failed: HTTP {}", status.as_u16()));
        }
        let Ok(decoded) = serde_json::from_str::<ProvisionResponse>(&text) else {
            return ProvisionOutcome::Failed("Malformed provisioning response".to_string());
        };
        let has_key = !require_virtual_key || !decoded.virtual_key.trim().is_empty();
        let has_token = !require_licence_token || !decoded.licence_token.trim().is_empty();
        if decoded.ok && has_key && has_token {
            ProvisionOutcome::Provisioned(Box::new(decoded.into()))
        } else {
            ProvisionOutcome::Denied {
                reason: if decoded.reason.is_empty() {
                    "not_verified".to_string()
                } else {
                    decoded.reason
                },
                message: decoded.message,
            }
        }
    }
}

#[derive(Clone)]
pub struct ProManager {
    settings: AppSettings,
    provisioner: ProKeyProvisioner,
    total_privacy: Arc<AtomicBool>,
}

/// Reads the active local Sovereign DeepSeek licence state directly from [`AppSettings`].
pub fn local_licence_state_from_settings(
    settings: &AppSettings,
    now_epoch_ms: i64,
) -> LocalLicenceState {
    let key = settings
        .get_string(KEY_PRO_LOCAL_LICENCE_KEY)
        .unwrap_or_default();
    if key.trim().is_empty() {
        return LocalLicenceState {
            key: String::new(),
            issued_at_epoch_ms: None,
            expires_at_epoch_ms: None,
            status: LicenceStatus::None,
        };
    }
    if !looks_like_deepseek_key(&key) {
        return LocalLicenceState {
            key,
            issued_at_epoch_ms: None,
            expires_at_epoch_ms: None,
            status: LicenceStatus::Invalid,
        };
    }
    let issued = settings
        .raw()
        .get_long(KEY_PRO_LOCAL_LICENCE_ISSUED_AT)
        .unwrap_or(now_epoch_ms);
    let expires = issued + LICENCE_TERM_DAYS * MILLIS_PER_DAY;
    let status = if now_epoch_ms >= expires {
        LicenceStatus::Expired
    } else {
        LicenceStatus::Active
    };
    LocalLicenceState {
        key,
        issued_at_epoch_ms: Some(issued),
        expires_at_epoch_ms: Some(expires),
        status,
    }
}

/// Resolves the effective feature-gating tier from persisted [`AppSettings`].
///
/// Mirrors `FeatureEntitlement.effectivePlan` in Android/KMP `ProFeature.kt`:
/// - An active [`ProPlan::Ultra`] cloud entitlement grants [`ProPlan::Ultra`].
/// - An active local licence or persisted Lifetime Unlock grants [`ProPlan::Pro`].
/// - An active cloud entitlement (`allowed == true`) grants its plan (defaulting to `Pro` if `Free`).
/// - Otherwise [`ProPlan::Free`].
pub fn effective_feature_plan(settings: &AppSettings, now_epoch_ms: i64) -> ProPlan {
    let ent: ProEntitlement = settings
        .get_string(KEY_PRO_ENTITLEMENT)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if ent.is_allowed_at(now_epoch_ms) && ent.plan == ProPlan::Ultra {
        return ProPlan::Ultra;
    }
    let lifetime = settings
        .raw()
        .get_bool(KEY_PRO_LIFETIME_UNLOCKED)
        .unwrap_or(false);
    if lifetime || local_licence_state_from_settings(settings, now_epoch_ms).is_active() {
        return ProPlan::Pro;
    }
    if ent.is_allowed_at(now_epoch_ms) {
        match ent.plan {
            ProPlan::Lite => ProPlan::Lite,
            ProPlan::Ultra => ProPlan::Ultra,
            ProPlan::Unlock | ProPlan::Pro | ProPlan::Free => ProPlan::Pro,
        }
    } else {
        ProPlan::Free
    }
}

/// Whether `feature` is locked for the current persisted entitlement at `now_epoch_ms`.
pub fn is_feature_locked(feature: ProFeature, settings: &AppSettings, now_epoch_ms: i64) -> bool {
    effective_feature_plan(settings, now_epoch_ms).feature_rank()
        < feature.minimum_plan().feature_rank()
}

/// Convenience wrapper over [`is_feature_locked`] using wall-clock UTC time.
pub fn is_feature_locked_now(feature: ProFeature, settings: &AppSettings) -> bool {
    is_feature_locked(feature, settings, chrono::Utc::now().timestamp_millis())
}

/// Maximum pending custom scheduled tasks allowed for the user's current plan.
pub fn custom_task_limit_for_settings(settings: &AppSettings, now_epoch_ms: i64) -> usize {
    if is_feature_locked(ProFeature::SchedulingUnlimited, settings, now_epoch_ms) {
        FREE_CUSTOM_TASK_LIMIT
    } else {
        usize::MAX
    }
}

/// Clamps a requested heartbeat interval to the Free-tier minimum (180 min) when
/// [`ProFeature::HeartbeatCustomization`] is locked.
pub fn effective_heartbeat_interval_minutes(
    requested_minutes: i64,
    settings: &AppSettings,
    now_epoch_ms: i64,
) -> i64 {
    if is_feature_locked(ProFeature::HeartbeatCustomization, settings, now_epoch_ms) {
        requested_minutes.max(FREE_MIN_HEARTBEAT_INTERVAL_MINUTES)
    } else {
        requested_minutes
    }
}

impl ProManager {
    pub fn new(settings: AppSettings, provisioner: ProKeyProvisioner) -> Self {
        Self {
            settings,
            provisioner,
            total_privacy: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_total_privacy(self, enabled: bool) -> Self {
        self.total_privacy.store(enabled, Ordering::SeqCst);
        self.provisioner.set_total_privacy(enabled);
        self
    }

    pub fn set_total_privacy(&self, enabled: bool) {
        self.total_privacy.store(enabled, Ordering::SeqCst);
        self.provisioner.set_total_privacy(enabled);
    }

    pub fn is_total_privacy(&self) -> bool {
        self.total_privacy.load(Ordering::SeqCst)
            || self.provisioner.is_total_privacy()
            || self
                .settings
                .raw()
                .get_bool(KEY_TOTAL_PRIVACY_MODE)
                .unwrap_or(false)
    }

    fn raw_entitlement(&self) -> ProEntitlement {
        self.settings
            .get_string(KEY_PRO_ENTITLEMENT)
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn entitlement_at(&self, now_epoch_ms: i64) -> ProEntitlement {
        self.raw_entitlement().effective_at(now_epoch_ms)
    }

    pub fn entitlement(&self) -> ProEntitlement {
        self.entitlement_at(chrono::Utc::now().timestamp_millis())
    }

    pub fn has_stored_licence_token(&self) -> bool {
        self.settings
            .get_string(KEY_PRO_LICENCE_KEY)
            .is_some_and(|token| !token.trim().is_empty())
    }

    pub fn quota(&self) -> QuotaStatus {
        self.settings
            .get_string(KEY_PRO_QUOTA)
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn free_quota(&self) -> QuotaStatus {
        self.settings
            .get_string(KEY_FREE_MANAGED_QUOTA)
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_else(|| QuotaStatus {
                limit_tokens: FREE_MONTHLY_OUTPUT_TOKENS,
                ..Default::default()
            })
    }

    fn stored_virtual_key(&self) -> String {
        self.settings
            .get_string(KEY_PRO_VIRTUAL_KEY)
            .filter(|key| key != "lifetime_no_cloud")
            .unwrap_or_default()
    }

    pub fn virtual_key_at(&self, now_epoch_ms: i64) -> String {
        if !self.entitlement_at(now_epoch_ms).allowed {
            return String::new();
        }
        self.stored_virtual_key()
    }

    pub fn virtual_key(&self) -> String {
        self.virtual_key_at(chrono::Utc::now().timestamp_millis())
    }

    pub fn free_virtual_key(&self) -> String {
        if self.is_total_privacy() {
            return String::new();
        }
        self.settings
            .get_string(KEY_FREE_MANAGED_VIRTUAL_KEY)
            .unwrap_or_default()
    }

    pub fn local_licence_state(&self, now_epoch_ms: i64) -> LocalLicenceState {
        local_licence_state_from_settings(&self.settings, now_epoch_ms)
    }

    pub fn effective_plan(&self, now_epoch_ms: i64) -> ProPlan {
        effective_feature_plan(&self.settings, now_epoch_ms)
    }

    pub fn is_feature_locked(&self, feature: ProFeature, now_epoch_ms: i64) -> bool {
        is_feature_locked(feature, &self.settings, now_epoch_ms)
    }

    pub fn is_pro_features_unlocked(&self, now_epoch_ms: i64) -> bool {
        effective_feature_plan(&self.settings, now_epoch_ms).feature_rank()
            >= ProPlan::Pro.feature_rank()
    }

    /// Redeems an activation code (`GESTU-XXXXX-...`), B2B `GESTU1.` licence, or offline `sk-...` key.
    pub async fn redeem(&self, raw_input: &str, now_epoch_ms: i64) -> Result<String, String> {
        let trimmed = raw_input.trim();
        if trimmed.is_empty() {
            return Err("Enter an activation code or key".to_string());
        }
        let device_id = self.settings.pro_device_id();

        if is_gestu_activation_code(trimmed) {
            if self.is_total_privacy() {
                return Err(
                    "Total Privacy Mode is enabled; outbound cloud activation is blocked."
                        .to_string(),
                );
            }
            match self.provisioner.claim_licence(trimmed, &device_id).await {
                ProvisionOutcome::Provisioned(p) => {
                    let ent = self.persist_provisioned(&p, now_epoch_ms);
                    if ent.allowed {
                        Ok(format!("Activated {} plan", p.plan.to_uppercase()))
                    } else {
                        Err("This subscription or licence has expired.".to_string())
                    }
                }
                ProvisionOutcome::Denied { reason, message } => Err(if message.is_empty() {
                    format!("Activation denied: {reason}")
                } else {
                    message
                }),
                ProvisionOutcome::Failed(err) => Err(err),
            }
        } else if trimmed.starts_with("GESTU1.")
            || trimmed.len() > 40 && !trimmed.starts_with("sk-")
        {
            if self.is_total_privacy() {
                return Err(
                    "Total Privacy Mode is enabled; outbound cloud provisioning is blocked."
                        .to_string(),
                );
            }
            match self
                .provisioner
                .provision_b2b_licence(trimmed, &device_id)
                .await
            {
                ProvisionOutcome::Provisioned(p) => {
                    let ent = self.persist_provisioned(&p, now_epoch_ms);
                    if ent.allowed {
                        Ok("Activated business licence".to_string())
                    } else {
                        Err("This licence has expired.".to_string())
                    }
                }
                ProvisionOutcome::Denied { reason, message } => Err(if message.is_empty() {
                    format!("Licence denied: {reason}")
                } else {
                    message
                }),
                ProvisionOutcome::Failed(err) => Err(err),
            }
        } else if looks_like_deepseek_key(trimmed) {
            self.settings.put_string(KEY_PRO_LOCAL_LICENCE_KEY, trimmed);
            self.settings
                .raw()
                .put_long(KEY_PRO_LOCAL_LICENCE_ISSUED_AT, now_epoch_ms);
            Ok("Activated 365-day Sovereign DeepSeek key".to_string())
        } else {
            Err(
                "Unrecognized key format (expected GESTU-XXXXX-..., GESTU1...., or sk-...)"
                    .to_string(),
            )
        }
    }

    pub async fn refresh(&self, need_key: bool, now_epoch_ms: i64) -> Result<(), String> {
        if self.is_total_privacy() {
            return Err(
                "Total Privacy Mode is enabled; outbound licence refresh is blocked.".to_string(),
            );
        }
        let token = self
            .settings
            .get_string(KEY_PRO_LICENCE_KEY)
            .unwrap_or_default();
        if token.trim().is_empty() {
            return Ok(());
        }
        let device_id = self.settings.pro_device_id();
        match self
            .provisioner
            .refresh_licence(&token, &device_id, need_key)
            .await
        {
            ProvisionOutcome::Provisioned(p) => {
                let ent = self.persist_provisioned(&p, now_epoch_ms);
                if ent.allowed {
                    Ok(())
                } else {
                    Err("Subscription or licence has expired.".to_string())
                }
            }
            ProvisionOutcome::Denied { reason, message } => {
                // Fail-closed: lock local entitlement on hard denial.
                let reason_lower = reason.trim().to_ascii_lowercase();
                if matches!(reason_lower.as_str(), "expired" | "licence_expired") {
                    self.mark_entitlement_expired();
                } else if matches!(
                    reason_lower.as_str(),
                    "revoked"
                        | "licence_revoked"
                        | "suspended"
                        | "invalid_token"
                        | "device_limit"
                        | "device_limit_exceeded"
                ) {
                    self.clear_pro_entitlement();
                }
                Err(if message.is_empty() { reason } else { message })
            }
            ProvisionOutcome::Failed(e) => Err(e),
        }
    }

    pub async fn release_seat(&self) {
        let token = self
            .settings
            .get_string(KEY_PRO_LICENCE_KEY)
            .unwrap_or_default();
        let vkey = self.stored_virtual_key();
        let device_id = self.settings.pro_device_id();
        if !self.is_total_privacy() {
            if !token.is_empty() {
                self.provisioner.release_licence(&token, &device_id).await;
            }
            if !vkey.is_empty() {
                self.provisioner.revoke_virtual_key(&vkey).await;
            }
        }
        self.clear_pro_entitlement();
        self.settings.remove(KEY_PRO_LICENCE_KEY);
    }

    pub async fn ensure_free_token(&self) -> Result<String, String> {
        FreeManagedCloudManager::new(self.settings.clone(), self.provisioner.clone())
            .ensure_free_token(false, chrono::Utc::now().timestamp_millis())
            .await
    }

    pub fn update_quota_from_response(&self, is_free_route: bool, quota: &QuotaStatus) {
        if let Ok(json) = serde_json::to_string(quota) {
            if is_free_route {
                self.settings.put_string(KEY_FREE_MANAGED_QUOTA, &json);
            } else {
                self.settings.put_string(KEY_PRO_QUOTA, &json);
            }
        }
    }

    /// An API key supplied for a Meta connection belongs to that connection.
    /// Keep legacy keyless Meta rows usable for existing managed subscriptions.
    pub fn managed_base_url_for_instance(&self, instance: &ServiceInstance) -> Option<String> {
        self.managed_base_url_for_snapshot(
            instance,
            &self.settings.instance_snapshot(&instance.instance_id),
        )
    }

    pub fn managed_base_url_for_snapshot(
        &self,
        instance: &ServiceInstance,
        snapshot: &gestu_storage::settings::InstanceSnapshot,
    ) -> Option<String> {
        if instance.service_id != MANAGED_SERVICE_ID || !snapshot.api_key().trim().is_empty() {
            return None;
        }
        self.managed_base_url_for_service(&service_by_id(&instance.service_id))
    }

    pub fn select_paid_cloud(&self) -> bool {
        if self.is_total_privacy()
            || self
                .managed_base_url_for_service(&service_by_id(MANAGED_SERVICE_ID))
                .is_none()
        {
            return false;
        }
        let mut instances = self.settings.configured_service_instances();
        if !instances
            .iter()
            .any(|i| i.instance_id == PAID_MANAGED_INSTANCE_ID)
        {
            instances.push(ServiceInstance {
                instance_id: PAID_MANAGED_INSTANCE_ID.into(),
                service_id: MANAGED_SERVICE_ID.into(),
            });
            self.settings.set_configured_service_instances(&instances);
        }
        self.settings
            .set_current_service_id(PAID_MANAGED_INSTANCE_ID);
        true
    }

    pub fn managed_base_url_for_service(&self, service: &ServiceDef) -> Option<String> {
        self.managed_base_url_for_service_at(service, chrono::Utc::now().timestamp_millis())
    }

    pub fn managed_base_url_for_service_at(
        &self,
        service: &ServiceDef,
        now_epoch_ms: i64,
    ) -> Option<String> {
        if service.id != MANAGED_SERVICE_ID {
            return None;
        }
        let ent = self.entitlement_at(now_epoch_ms);
        let quota = self.quota();
        let vkey = self.virtual_key_at(now_epoch_ms);
        if !ent.allowed || ent.plan == ProPlan::Unlock || vkey.trim().is_empty() {
            return None;
        }
        if ent.plan != ProPlan::Ultra && !quota.is_ppm() && quota.is_exhausted() {
            return None;
        }
        let stored = self
            .settings
            .get_string(KEY_PRO_PROXY_BASE_URL)
            .unwrap_or_default();
        Some(if stored.is_empty() {
            MANAGED_PROXY_BASE_URL.to_string()
        } else {
            sanitize_proxy_base_url(&stored)
        })
    }

    pub fn display_name_for_instance(&self, instance: &ServiceInstance) -> String {
        if instance.instance_id == FREE_MANAGED_INSTANCE_ID {
            return "Gestu Cloud (Free)".into();
        }
        let svc = service_by_id(&instance.service_id);
        let base_url = self.settings.instance_base_url(&instance.instance_id);
        let free_id = self
            .settings
            .get_string(KEY_FREE_MANAGED_INSTANCE_ID)
            .unwrap_or_default();
        if (!free_id.is_empty() && instance.instance_id == free_id)
            || is_managed_gateway_url(&base_url)
            || self.managed_base_url_for_instance(instance).is_some()
        {
            let is_free_row = (!free_id.is_empty() && instance.instance_id == free_id)
                || (svc.id == "openai-compatible" && is_managed_gateway_url(&base_url));
            if !is_free_row && self.entitlement().plan == ProPlan::Ultra {
                ULTRA_DISPLAY_NAME.to_string()
            } else {
                MANAGED_DISPLAY_NAME.to_string()
            }
        } else {
            svc.display_name.to_string()
        }
    }

    pub fn managed_prompt_alias(&self, instance: &ServiceInstance) -> Option<String> {
        self.managed_prompt_alias_for_snapshot(
            instance,
            &self.settings.instance_snapshot(&instance.instance_id),
        )
    }

    pub fn managed_prompt_alias_for_snapshot(
        &self,
        instance: &ServiceInstance,
        snapshot: &gestu_storage::settings::InstanceSnapshot,
    ) -> Option<String> {
        let svc = service_by_id(&instance.service_id);
        let base_url = snapshot.base_url();
        if is_managed_gateway_url(&base_url) && svc.id == "openai-compatible" {
            return Some(FREE_MANAGED_MODEL_ALIAS.to_string());
        }
        if self
            .managed_base_url_for_snapshot(instance, snapshot)
            .is_some()
        {
            return Some(self.entitlement().plan.model_alias().to_string());
        }
        None
    }

    fn persist_provisioned(&self, p: &ProvisionedPayload, now_epoch_ms: i64) -> ProEntitlement {
        let plan = ProPlan::from_product_or_plan(&p.plan, "");
        let candidate = ProEntitlement {
            allowed: true,
            plan,
            product_id: if p.licence_id.is_empty() {
                if plan == ProPlan::Ultra {
                    "gestu_ultra_licence".to_string()
                } else {
                    "gestu_pro_licence".to_string()
                }
            } else {
                p.licence_id.clone()
            },
            status: if p.status.is_empty() {
                "active".to_string()
            } else {
                p.status.clone()
            },
            expires_at_epoch_ms: p.expires_at_epoch_ms,
            grace_period_ends_at_epoch_ms: p.grace_period_ends_at_epoch_ms,
            licence_id: p.licence_id.clone(),
            devices_used: p.devices_used,
            device_limit: p.device_limit,
        };
        let ent = candidate.effective_at(now_epoch_ms);

        // The lifetime response carries a placeholder to satisfy the wire contract.
        // Its entitlement grants tools only. Keep the separate Free credential intact.
        // Expired or disallowed entitlements must never persist a usable virtual key.
        if !ent.allowed || plan == ProPlan::Unlock {
            self.settings.remove(KEY_PRO_VIRTUAL_KEY);
            self.settings.remove(KEY_PRO_QUOTA);
        } else if !p.virtual_key.trim().is_empty() {
            self.settings
                .put_string(KEY_PRO_VIRTUAL_KEY, &p.virtual_key);
        }
        if !p.licence_token.trim().is_empty() {
            self.settings
                .put_string(KEY_PRO_LICENCE_KEY, &p.licence_token);
        }
        self.settings
            .put_string(KEY_PRO_PROXY_BASE_URL, &p.proxy_base_url);

        if let Ok(json) = serde_json::to_string(&ent) {
            self.settings.put_string(KEY_PRO_ENTITLEMENT, &json);
        }

        if ent.allowed
            && plan != ProPlan::Unlock
            && (p.quota_used.is_some() || p.quota_limit.is_some())
        {
            let q = QuotaStatus {
                period_id: p.quota_period.clone(),
                used_tokens: p.quota_used.unwrap_or(0),
                limit_tokens: p.quota_limit.unwrap_or(if plan == ProPlan::Ultra {
                    0
                } else {
                    crate::stream::PRO_MONTHLY_INCLUDED_TOKENS
                }),
                renews_at_epoch_ms: p.quota_renews_at_epoch_ms,
                quota_mode: p.quota_mode.clone(),
                ..Default::default()
            };
            if let Ok(qjson) = serde_json::to_string(&q) {
                self.settings.put_string(KEY_PRO_QUOTA, &qjson);
            }
        }
        ent
    }

    fn mark_entitlement_expired(&self) {
        let mut ent = self.raw_entitlement();
        ent.allowed = false;
        ent.plan = ProPlan::Free;
        ent.status = "expired".to_string();
        if let Ok(json) = serde_json::to_string(&ent) {
            self.settings.put_string(KEY_PRO_ENTITLEMENT, &json);
        }
        self.settings.remove(KEY_PRO_VIRTUAL_KEY);
    }

    fn clear_pro_entitlement(&self) {
        self.settings.remove(KEY_PRO_ENTITLEMENT);
        self.settings.remove(KEY_PRO_VIRTUAL_KEY);
    }
}

// -----------------------------------------------------------------------------
// Free Managed Cloud (`FreeManagedCloud.kt` & `FreeManagedCloudManager.kt`)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FreeManagedCloudPhase {
    #[default]
    Unavailable,
    Idle,
    BlockedPrivacy,
    Provisioning,
    Ready,
    Repairing,
    Denied,
    Failed,
    QuotaExhausted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreeManagedCloudState {
    pub phase: FreeManagedCloudPhase,
    pub has_credential: bool,
    pub provisioned_at_epoch_ms: i64,
    pub expires_at_epoch_ms: Option<i64>,
    pub quota: QuotaStatus,
    pub last_error: Option<String>,
    pub last_attempt_at_epoch_ms: i64,
}

impl Default for FreeManagedCloudState {
    fn default() -> Self {
        Self {
            phase: FreeManagedCloudPhase::Unavailable,
            has_credential: false,
            provisioned_at_epoch_ms: 0,
            expires_at_epoch_ms: None,
            quota: QuotaStatus {
                limit_tokens: FREE_MONTHLY_OUTPUT_TOKENS,
                ..Default::default()
            },
            last_error: None,
            last_attempt_at_epoch_ms: 0,
        }
    }
}

impl FreeManagedCloudState {
    /// Server-guided routing: never locks out locally on `QuotaExhausted` or elapsed time.
    /// Only Total Privacy Mode or explicit provisioning denial blocks Free managed routing.
    pub fn can_route(&self) -> bool {
        self.has_credential
            && self.phase != FreeManagedCloudPhase::Denied
            && self.phase != FreeManagedCloudPhase::BlockedPrivacy
    }
}

/// Normalizes the Free managed gateway base URL so it always targets `https://api.gestu.ca/.../v1`.
pub fn normalize_free_managed_base_url(raw_url: &str) -> String {
    let sanitized = sanitize_proxy_base_url(raw_url);
    let trimmed = sanitized.trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1")
    }
}

/// Computes the UTC billing period (`YYYY-MM`) for `epoch_ms` using Howard Hinnant's civil-from-days.
pub fn billing_period_id_for(epoch_ms: i64) -> String {
    let days = epoch_ms.div_euclid(MILLIS_PER_DAY);
    let mut z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    z -= era * 146_097;
    let doe = z - z / 1460 + z / 36_524 - z / 146_096;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}")
}

/// Rolls a stored Free managed quota forward when the UTC billing month advances.
pub fn roll_free_managed_quota_if_needed(status: &QuotaStatus, now_epoch_ms: i64) -> QuotaStatus {
    let current = billing_period_id_for(now_epoch_ms);
    if status.period_id == current {
        return status.clone();
    }
    if !status.period_id.is_empty() && status.period_id >= current {
        return status.clone();
    }
    let mut next = status.clone();
    next.period_id = current;
    next.used_tokens = 0;
    next.output_tokens_used = 0;
    next.input_tokens_used = 0;
    if next.limit_tokens <= 0 {
        next.limit_tokens = FREE_MONTHLY_OUTPUT_TOKENS;
    }
    next
}

/// Manages the Always-Free Gestu managed-cloud credential, service row, backoff, and server-guided
/// quota telemetry. Never locks out locally on usage counters or elapsed time; Cloudflare governs
/// limits directly, and HTTP 401 triggers automatic credential repair via [`Self::note_unauthorized`].
#[derive(Clone)]
pub struct FreeManagedCloudManager {
    inner: Arc<FreeManagedCloudInner>,
}

struct FreeManagedCloudInner {
    settings: AppSettings,
    provisioner: ProKeyProvisioner,
    is_available: AtomicBool,
    total_privacy: AtomicBool,
    provision_lock: AsyncMutex<()>,
    last_repair_at_ms: AtomicI64,
    state: RwLock<FreeManagedCloudState>,
}

impl FreeManagedCloudManager {
    pub fn is_available(&self) -> bool {
        !self.is_total_privacy() && self.inner.is_available.load(Ordering::SeqCst)
    }

    fn is_opted_in(&self) -> bool {
        self.inner
            .settings
            .raw()
            .get_bool(FREE_CLOUD_OPT_IN)
            .unwrap_or(false)
    }

    pub fn status_label(&self) -> String {
        if self.is_total_privacy() {
            "Off (Total Privacy)".into()
        } else if !self.inner.is_available.load(Ordering::SeqCst) {
            "Unavailable".into()
        } else {
            "Always-free · server-guided".into()
        }
    }

    /// Checks that Always-Free Gestu Cloud is permitted by privacy settings and explicitly
    /// selected by the user. Never enforces an in-app reply cap, token cap, or timeframe lock.
    pub fn check_access(&self) -> Result<(), String> {
        if self.is_total_privacy() || !self.inner.is_available.load(Ordering::SeqCst) {
            return Err("Gestu Cloud is off. Choose a local model.".into());
        }
        if !self.is_managed_instance(&self.inner.settings.current_service_id())
            || !self.is_opted_in()
        {
            return Err(
                "Select Gestu Cloud before sending, or choose a local model or API key.".into(),
            );
        }
        Ok(())
    }

    pub fn select_for_chat(&self) -> bool {
        if !self.is_available() {
            return false;
        }
        self.ensure_service_configured(false);
        let settings = &self.inner.settings;
        settings.raw().put_bool(FREE_CLOUD_OPT_IN, true);
        let id = settings
            .get_string(KEY_FREE_MANAGED_INSTANCE_ID)
            .unwrap_or_else(|| FREE_MANAGED_INSTANCE_ID.into());
        settings.set_current_service_id(&id);
        true
    }

    pub fn new(settings: AppSettings, provisioner: ProKeyProvisioner) -> Self {
        let initial_quota = settings
            .get_string(KEY_FREE_MANAGED_QUOTA)
            .and_then(|raw| serde_json::from_str::<QuotaStatus>(&raw).ok())
            .map(|mut q| {
                if q.limit_tokens <= 0 {
                    q.limit_tokens = FREE_MONTHLY_OUTPUT_TOKENS;
                }
                q
            })
            .unwrap_or_else(|| QuotaStatus {
                limit_tokens: FREE_MONTHLY_OUTPUT_TOKENS,
                ..Default::default()
            });

        let inner = Arc::new(FreeManagedCloudInner {
            settings,
            provisioner,
            is_available: AtomicBool::new(true),
            total_privacy: AtomicBool::new(false),
            provision_lock: AsyncMutex::new(()),
            last_repair_at_ms: AtomicI64::new(0),
            state: RwLock::new(FreeManagedCloudState {
                phase: FreeManagedCloudPhase::Idle,
                quota: initial_quota,
                ..Default::default()
            }),
        });
        let mgr = Self { inner };
        let phase = mgr.derive_default_phase();
        mgr.publish_phase(phase);
        mgr
    }

    pub fn with_available(self, available: bool) -> Self {
        self.inner.is_available.store(available, Ordering::SeqCst);
        let phase = self.derive_default_phase();
        self.publish_phase(phase);
        self
    }

    pub fn with_total_privacy(self, enabled: bool) -> Self {
        self.set_total_privacy(enabled);
        self
    }

    pub fn set_total_privacy(&self, enabled: bool) {
        self.inner.total_privacy.store(enabled, Ordering::SeqCst);
        self.inner.provisioner.set_total_privacy(enabled);
        let phase = self.derive_default_phase();
        self.publish_phase(phase);
    }

    pub fn is_total_privacy(&self) -> bool {
        self.inner.total_privacy.load(Ordering::SeqCst)
            || self.inner.provisioner.is_total_privacy()
            || self
                .inner
                .settings
                .raw()
                .get_bool(KEY_TOTAL_PRIVACY_MODE)
                .unwrap_or(false)
    }

    pub fn state(&self) -> FreeManagedCloudState {
        read_recover(&self.inner.state).clone()
    }

    pub fn is_managed_instance(&self, instance_id: &str) -> bool {
        if instance_id == FREE_MANAGED_INSTANCE_ID {
            return true;
        }
        let stored = self
            .inner
            .settings
            .get_string(KEY_FREE_MANAGED_INSTANCE_ID)
            .unwrap_or_default();
        !stored.is_empty() && stored == instance_id
    }

    /// True when `(instance_id, service_id, base_url)` targets the Gestu Free managed route.
    pub fn is_free_managed_route(
        &self,
        instance_id: &str,
        service_id: &str,
        base_url: &str,
    ) -> bool {
        self.is_managed_instance(instance_id)
            || (service_id == "openai-compatible" && is_managed_gateway_url(base_url))
    }

    pub fn virtual_key(&self, _now_epoch_ms: i64) -> String {
        if !self.is_total_privacy() && self.has_usable_credential() {
            self.stored_key()
        } else {
            String::new()
        }
    }

    pub fn base_url(&self) -> String {
        let raw = self
            .inner
            .settings
            .get_string(KEY_FREE_MANAGED_BASE_URL)
            .unwrap_or_default();
        normalize_free_managed_base_url(&raw)
    }

    pub fn model_alias(&self) -> &'static str {
        FREE_MANAGED_MODEL_ALIAS
    }

    pub fn can_route(&self, _now_epoch_ms: i64) -> bool {
        self.check_access().is_ok() && self.state().can_route() && self.has_usable_credential()
    }

    /// Ensures this device holds a Free managed-cloud token, registering `pro_device_id`
    /// with `/api/provision-free-token`, wiring the `gestu-free-managed-cloud` instance row, and
    /// honoring Total Privacy Mode and provision backoff. Never discards a held token based on
    /// local elapsed time; server HTTP 401 repairs via [`Self::note_unauthorized`].
    pub async fn ensure_free_token(
        &self,
        force: bool,
        now_epoch_ms: i64,
    ) -> Result<String, String> {
        if !self.inner.is_available.load(Ordering::SeqCst) {
            self.publish_phase(FreeManagedCloudPhase::Unavailable);
            return Err("Free Managed Cloud is unavailable in this build.".to_string());
        }
        if self.is_total_privacy() {
            self.publish_phase(FreeManagedCloudPhase::BlockedPrivacy);
            return Err(
                "Total Privacy Mode is enabled; Free Managed Cloud provisioning is blocked."
                    .to_string(),
            );
        }

        self.check_access()?;
        self.reconcile_quota_period(now_epoch_ms);

        if self.has_usable_credential() {
            self.ensure_service_configured(false);
            self.publish_phase(FreeManagedCloudPhase::Ready);
            return Ok(self.stored_key());
        }

        let _guard = self.inner.provision_lock.lock().await;
        self.check_access()?;
        if self.is_total_privacy() {
            self.publish_phase(FreeManagedCloudPhase::BlockedPrivacy);
            return Err("Total Privacy is on. Choose a local model.".into());
        }
        if self.has_usable_credential() {
            self.publish_phase(FreeManagedCloudPhase::Ready);
            return Ok(self.stored_key());
        }

        let last_attempt = self
            .inner
            .settings
            .raw()
            .get_long(KEY_FREE_MANAGED_LAST_ATTEMPT_AT)
            .unwrap_or(0);
        if !force
            && last_attempt > 0
            && now_epoch_ms.saturating_sub(last_attempt) < FREE_MANAGED_MIN_PROVISION_INTERVAL_MS
        {
            return Err("Free token provisioning is rate-limited; retry shortly.".to_string());
        }

        self.inner
            .settings
            .raw()
            .put_long(KEY_FREE_MANAGED_LAST_ATTEMPT_AT, now_epoch_ms);
        self.publish_phase(FreeManagedCloudPhase::Provisioning);

        let device_id = self.inner.settings.pro_device_id();
        let outcome = self
            .inner
            .provisioner
            .provision_free_token(&device_id)
            .await;
        self.apply_provision_outcome(outcome, now_epoch_ms)
    }

    /// Re-mints the device credential after a gateway 401 (rate-limited).
    pub async fn note_unauthorized(&self, now_epoch_ms: i64) -> Result<String, String> {
        self.check_access()?;
        if !self.inner.is_available.load(Ordering::SeqCst) || self.is_total_privacy() {
            return Err("Free Managed Cloud repair blocked.".to_string());
        }
        let prev = self.inner.last_repair_at_ms.load(Ordering::SeqCst);
        if prev > 0 && now_epoch_ms.saturating_sub(prev) < FREE_MANAGED_MIN_REPAIR_INTERVAL_MS {
            return Err("Free Managed Cloud repair rate-limited.".to_string());
        }
        let _guard = self.inner.provision_lock.lock().await;
        self.inner
            .last_repair_at_ms
            .store(now_epoch_ms, Ordering::SeqCst);
        self.inner
            .settings
            .put_string(KEY_FREE_MANAGED_VIRTUAL_KEY, "");
        self.inner
            .settings
            .raw()
            .put_long(KEY_FREE_MANAGED_EXPIRES_AT, 0);
        self.publish_phase(FreeManagedCloudPhase::Repairing);

        let device_id = self.inner.settings.pro_device_id();
        let outcome = self
            .inner
            .provisioner
            .provision_free_token(&device_id)
            .await;
        self.apply_provision_outcome(outcome, now_epoch_ms)
    }

    /// Adopts quota headers reported on a successful Free managed response.
    pub fn adopt_quota(
        &self,
        status: Option<&QuotaStatus>,
        turn_output_tokens: i64,
        now_epoch_ms: i64,
    ) {
        let extra = turn_output_tokens.max(0);
        let current = self.state().quota;
        let next = match status {
            None => {
                let mut rolled = roll_free_managed_quota_if_needed(&current, now_epoch_ms);
                if !rolled.is_ppm() {
                    rolled.used_tokens = rolled.used_tokens.saturating_add(extra);
                }
                rolled.output_tokens_used = rolled.output_tokens_used.saturating_add(extra);
                if rolled.limit_tokens <= 0 {
                    rolled.limit_tokens = FREE_MONTHLY_OUTPUT_TOKENS;
                }
                rolled
            }
            Some(s) => {
                let mut next = s.clone();
                if next.period_id.is_empty() {
                    next.period_id = if current.period_id.is_empty() {
                        billing_period_id_for(now_epoch_ms)
                    } else {
                        current.period_id.clone()
                    };
                }
                if !next.is_ppm() {
                    next.used_tokens = next.used_tokens.max(0).saturating_add(extra);
                }
                if next.limit_tokens <= 0 {
                    next.limit_tokens = if current.limit_tokens > 0 {
                        current.limit_tokens
                    } else {
                        FREE_MONTHLY_OUTPUT_TOKENS
                    };
                }
                next.output_tokens_used = next.output_tokens_used.max(0).saturating_add(extra);
                next
            }
        };
        self.persist_quota(&next);
        self.ensure_service_configured(false);
        self.publish_phase(FreeManagedCloudPhase::Ready);
    }

    /// Records server-reported quota telemetry on HTTP 402/429 without disabling or locking out
    /// the Free managed route locally (Cloudflare governs every subsequent request directly).
    pub fn note_quota_exhausted(
        &self,
        status: Option<&QuotaStatus>,
        detail: Option<&str>,
        now_epoch_ms: i64,
    ) {
        let current = self.state().quota;
        let limit = status
            .map(|s| s.limit_tokens)
            .filter(|&l| l > 0)
            .or_else(|| (current.limit_tokens > 0).then_some(current.limit_tokens))
            .unwrap_or(FREE_MONTHLY_OUTPUT_TOKENS);
        let period_id = status
            .map(|s| s.period_id.clone())
            .filter(|p| !p.is_empty())
            .or_else(|| (!current.period_id.is_empty()).then(|| current.period_id.clone()))
            .unwrap_or_else(|| billing_period_id_for(now_epoch_ms));
        let next = QuotaStatus {
            period_id,
            used_tokens: status
                .map(|s| s.used_tokens)
                .unwrap_or(0)
                .max(limit)
                .max(current.used_tokens),
            limit_tokens: limit,
            renews_at_epoch_ms: status
                .and_then(|s| s.renews_at_epoch_ms)
                .or(current.renews_at_epoch_ms),
            quota_mode: status
                .map(|s| s.quota_mode.clone())
                .filter(|m| !m.is_empty())
                .unwrap_or(current.quota_mode),
            quota_unit: status
                .map(|s| s.quota_unit.clone())
                .filter(|u| !u.is_empty())
                .unwrap_or(current.quota_unit),
            input_tokens_used: status
                .map(|s| s.input_tokens_used)
                .unwrap_or(current.input_tokens_used),
            input_tokens_limit: status
                .map(|s| s.input_tokens_limit)
                .filter(|&l| l > 0)
                .unwrap_or(current.input_tokens_limit),
            output_tokens_used: status
                .map(|s| s.output_tokens_used)
                .unwrap_or(current.output_tokens_used)
                .max(limit),
            output_tokens_limit: status
                .map(|s| s.output_tokens_limit)
                .filter(|&l| l > 0)
                .unwrap_or(limit),
        };
        self.persist_quota(&next);
        if let Some(d) = detail
            && !d.trim().is_empty()
        {
            self.inner
                .settings
                .put_string(KEY_FREE_MANAGED_LAST_ERROR, d.trim());
        }
        self.publish_phase(FreeManagedCloudPhase::QuotaExhausted);
    }

    /// Reconciles the Free managed instance row against current Pro status and privacy mode.
    /// When a paid Pro/Lite plan expires (`is_pro_active == false`) and Total Privacy is off,
    /// any held or opted-in Free managed route cleanly re-enables regardless of elapsed time.
    pub fn reconcile_route(&self, is_pro_active: bool, now_epoch_ms: i64) {
        if !self.inner.is_available.load(Ordering::SeqCst) {
            return;
        }
        if is_pro_active || self.is_total_privacy() {
            self.disable_free_managed_row();
            if self.is_total_privacy() {
                self.publish_phase(FreeManagedCloudPhase::BlockedPrivacy);
            }
            return;
        }
        self.reconcile_quota_period(now_epoch_ms);
        if self.has_usable_credential() {
            self.ensure_service_configured(false);
            self.publish_phase(FreeManagedCloudPhase::Ready);
        } else if self.is_opted_in() {
            self.ensure_service_configured(false);
            self.publish_phase(FreeManagedCloudPhase::Idle);
        } else {
            self.disable_free_managed_row();
        }
    }

    fn apply_provision_outcome(
        &self,
        outcome: ProvisionOutcome,
        now_epoch_ms: i64,
    ) -> Result<String, String> {
        match outcome {
            ProvisionOutcome::Provisioned(p) => {
                let key = p.virtual_key.trim().to_string();
                if key.is_empty() {
                    let msg = "The Free managed cloud returned an empty credential.".to_string();
                    self.inner
                        .settings
                        .put_string(KEY_FREE_MANAGED_LAST_ERROR, &msg);
                    self.publish_phase(FreeManagedCloudPhase::Failed);
                    return Err(msg);
                }
                let normalized_base = normalize_free_managed_base_url(&p.proxy_base_url);
                self.inner
                    .settings
                    .put_string(KEY_FREE_MANAGED_VIRTUAL_KEY, &key);
                self.inner
                    .settings
                    .put_string(KEY_FREE_MANAGED_BASE_URL, &normalized_base);
                self.inner
                    .settings
                    .raw()
                    .put_long(KEY_FREE_MANAGED_PROVISIONED_AT, now_epoch_ms);
                self.inner.settings.raw().put_long(
                    KEY_FREE_MANAGED_EXPIRES_AT,
                    p.expires_at_epoch_ms.unwrap_or(0),
                );
                self.inner
                    .settings
                    .put_string(KEY_FREE_MANAGED_LAST_ERROR, "");

                let quota = QuotaStatus {
                    period_id: if p.quota_period.is_empty() {
                        billing_period_id_for(now_epoch_ms)
                    } else {
                        p.quota_period
                    },
                    used_tokens: p.quota_used.unwrap_or(0).max(0),
                    limit_tokens: p.quota_limit.unwrap_or(FREE_MONTHLY_OUTPUT_TOKENS),
                    renews_at_epoch_ms: p.quota_renews_at_epoch_ms,
                    quota_mode: p.quota_mode,
                    ..Default::default()
                };
                self.persist_quota(&quota);
                self.ensure_service_configured(false);
                self.publish_phase(FreeManagedCloudPhase::Ready);
                Ok(key)
            }
            ProvisionOutcome::Denied { reason, message } => {
                let detail = if message.trim().is_empty() {
                    reason.clone()
                } else {
                    message
                };
                if reason == "blocked_privacy" {
                    self.publish_phase(FreeManagedCloudPhase::BlockedPrivacy);
                    return Err(detail);
                }
                if reason == "rate_limited" {
                    self.inner
                        .settings
                        .put_string(KEY_FREE_MANAGED_LAST_ERROR, &detail);
                    self.publish_phase(FreeManagedCloudPhase::Failed);
                    return Err(detail);
                }
                self.inner
                    .settings
                    .put_string(KEY_FREE_MANAGED_VIRTUAL_KEY, "");
                self.inner
                    .settings
                    .put_string(KEY_FREE_MANAGED_LAST_ERROR, &detail);
                self.disable_free_managed_row();
                self.publish_phase(FreeManagedCloudPhase::Denied);
                Err(detail)
            }
            ProvisionOutcome::Failed(err) => {
                self.inner
                    .settings
                    .put_string(KEY_FREE_MANAGED_LAST_ERROR, &err);
                self.publish_phase(FreeManagedCloudPhase::Failed);
                Err(err)
            }
        }
    }

    fn ensure_service_configured(&self, is_pro_active: bool) {
        if is_pro_active || !self.inner.is_available.load(Ordering::SeqCst) {
            return;
        }
        let mut instances = self.inner.settings.configured_service_instances();
        let existing_id = instances
            .iter()
            .find(|i| self.is_managed_instance(&i.instance_id))
            .map(|i| i.instance_id.clone());
        let instance_id = existing_id.unwrap_or_else(|| {
            instances.push(ServiceInstance {
                instance_id: FREE_MANAGED_INSTANCE_ID.to_string(),
                service_id: "openai-compatible".to_string(),
            });
            self.inner
                .settings
                .set_configured_service_instances(&instances);
            FREE_MANAGED_INSTANCE_ID.to_string()
        });
        self.inner
            .settings
            .put_string(KEY_FREE_MANAGED_INSTANCE_ID, &instance_id);
        self.inner
            .settings
            .set_instance_base_url(&instance_id, &self.base_url());
        self.inner
            .settings
            .set_instance_model_id(&instance_id, FREE_MANAGED_MODEL_ALIAS);
        self.inner
            .settings
            .set_service_instance_enabled(&instance_id, true);
    }

    fn disable_free_managed_row(&self) {
        let id = self
            .inner
            .settings
            .get_string(KEY_FREE_MANAGED_INSTANCE_ID)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| FREE_MANAGED_INSTANCE_ID.to_string());
        self.inner.settings.set_service_instance_enabled(&id, false);
    }

    fn stored_key(&self) -> String {
        self.inner
            .settings
            .get_string(KEY_FREE_MANAGED_VIRTUAL_KEY)
            .unwrap_or_default()
    }

    fn has_usable_credential(&self) -> bool {
        !self.stored_key().trim().is_empty()
    }

    fn reconcile_quota_period(&self, now_epoch_ms: i64) {
        let current = self.state().quota;
        let rolled = roll_free_managed_quota_if_needed(&current, now_epoch_ms);
        if rolled != current {
            self.persist_quota(&rolled);
        }
    }

    fn persist_quota(&self, next: &QuotaStatus) {
        if let Ok(json) = serde_json::to_string(next) {
            self.inner
                .settings
                .put_string(KEY_FREE_MANAGED_QUOTA, &json);
        }
        write_recover(&self.inner.state).quota = next.clone();
    }

    fn derive_default_phase(&self) -> FreeManagedCloudPhase {
        if !self.inner.is_available.load(Ordering::SeqCst) {
            return FreeManagedCloudPhase::Unavailable;
        }
        if self.is_total_privacy() {
            return FreeManagedCloudPhase::BlockedPrivacy;
        }
        if self.has_usable_credential() {
            FreeManagedCloudPhase::Ready
        } else if self
            .inner
            .settings
            .get_string(KEY_FREE_MANAGED_LAST_ERROR)
            .is_some_and(|e| !e.trim().is_empty())
        {
            FreeManagedCloudPhase::Failed
        } else {
            FreeManagedCloudPhase::Idle
        }
    }

    fn publish_phase(&self, phase: FreeManagedCloudPhase) {
        let exp = self
            .inner
            .settings
            .raw()
            .get_long(KEY_FREE_MANAGED_EXPIRES_AT)
            .unwrap_or(0);
        let last_err = self
            .inner
            .settings
            .get_string(KEY_FREE_MANAGED_LAST_ERROR)
            .filter(|s| !s.trim().is_empty());
        let mut st = write_recover(&self.inner.state);
        st.phase = phase;
        st.has_credential = self.has_usable_credential();
        st.provisioned_at_epoch_ms = self
            .inner
            .settings
            .raw()
            .get_long(KEY_FREE_MANAGED_PROVISIONED_AT)
            .unwrap_or(0);
        st.expires_at_epoch_ms = (exp > 0).then_some(exp);
        st.last_error = last_err;
        st.last_attempt_at_epoch_ms = self
            .inner
            .settings
            .raw()
            .get_long(KEY_FREE_MANAGED_LAST_ATTEMPT_AT)
            .unwrap_or(0);
    }
}

#[cfg(test)]
mod pro_feature_tests {
    use std::sync::Arc;

    use gestu_crypto::InMemorySettings;
    use gestu_storage::settings::{
        AppSettings, KEY_PRO_ENTITLEMENT, KEY_PRO_LIFETIME_UNLOCKED,
        KEY_PRO_LOCAL_LICENCE_ISSUED_AT, KEY_PRO_LOCAL_LICENCE_KEY,
    };

    use super::*;

    fn fresh_settings() -> AppSettings {
        AppSettings::new(Arc::new(InMemorySettings::default()))
    }

    const ALL_FEATURES: [ProFeature; 10] = [
        ProFeature::GestuBuild,
        ProFeature::SchedulingUnlimited,
        ProFeature::MemoryManagement,
        ProFeature::CustomSystemPrompt,
        ProFeature::McpServers,
        ProFeature::CustomSkills,
        ProFeature::FullAccessMode,
        ProFeature::HeartbeatCustomization,
        ProFeature::SettingsExport,
        ProFeature::PremiumVoices,
    ];

    #[test]
    fn free_tier_locks_all_ten_paid_features_and_enforces_limits() {
        let s = fresh_settings();
        let now = 1_700_000_000_000i64;
        assert_eq!(effective_feature_plan(&s, now), ProPlan::Free);
        for f in ALL_FEATURES {
            assert!(
                is_feature_locked(f, &s, now),
                "{f:?} must be locked on Free"
            );
        }
        assert_eq!(
            custom_task_limit_for_settings(&s, now),
            FREE_CUSTOM_TASK_LIMIT
        );
        assert_eq!(effective_heartbeat_interval_minutes(30, &s, now), 180);
        assert_eq!(effective_heartbeat_interval_minutes(240, &s, now), 240);
    }

    #[test]
    fn lite_tier_unlocks_lite_features_only_and_keeps_pro_locked() {
        let s = fresh_settings();
        let ent = ProEntitlement {
            allowed: true,
            plan: ProPlan::Lite,
            ..Default::default()
        };
        s.put_string(KEY_PRO_ENTITLEMENT, &serde_json::to_string(&ent).unwrap());
        let now = 1_700_000_000_000i64;

        assert_eq!(effective_feature_plan(&s, now), ProPlan::Lite);
        assert!(!is_feature_locked(ProFeature::MemoryManagement, &s, now));
        assert!(!is_feature_locked(ProFeature::CustomSystemPrompt, &s, now));
        assert!(!is_feature_locked(ProFeature::SchedulingUnlimited, &s, now));
        assert_eq!(custom_task_limit_for_settings(&s, now), usize::MAX);

        assert!(is_feature_locked(ProFeature::GestuBuild, &s, now));
        assert!(is_feature_locked(ProFeature::McpServers, &s, now));
        assert!(is_feature_locked(ProFeature::CustomSkills, &s, now));
        assert!(is_feature_locked(ProFeature::FullAccessMode, &s, now));
        assert!(is_feature_locked(
            ProFeature::HeartbeatCustomization,
            &s,
            now
        ));
        assert!(is_feature_locked(ProFeature::SettingsExport, &s, now));
        assert!(is_feature_locked(ProFeature::PremiumVoices, &s, now));
        assert_eq!(effective_heartbeat_interval_minutes(30, &s, now), 180);
    }

    #[test]
    fn pro_lifetime_unlock_and_active_local_licence_unlock_everything() {
        let now = 1_700_000_000_000i64;

        // Lifetime unlock
        let s1 = fresh_settings();
        s1.raw().put_bool(KEY_PRO_LIFETIME_UNLOCKED, true);
        assert_eq!(effective_feature_plan(&s1, now), ProPlan::Pro);
        for f in ALL_FEATURES {
            assert!(
                !is_feature_locked(f, &s1, now),
                "{f:?} should unlock on Lifetime"
            );
        }
        assert_eq!(effective_heartbeat_interval_minutes(30, &s1, now), 30);

        // Active Sovereign DeepSeek local licence
        let s2 = fresh_settings();
        s2.put_string(KEY_PRO_LOCAL_LICENCE_KEY, "sk-1234567890abcdefghij");
        s2.raw()
            .put_long(KEY_PRO_LOCAL_LICENCE_ISSUED_AT, now - MILLIS_PER_DAY);
        assert_eq!(effective_feature_plan(&s2, now), ProPlan::Pro);
        for f in ALL_FEATURES {
            assert!(!is_feature_locked(f, &s2, now));
        }

        // Expired Sovereign DeepSeek local licence falls back to Free
        let expired_now = now + (LICENCE_TERM_DAYS + 1) * MILLIS_PER_DAY;
        assert_eq!(effective_feature_plan(&s2, expired_now), ProPlan::Free);
        assert!(is_feature_locked(ProFeature::GestuBuild, &s2, expired_now));
    }

    #[test]
    fn canceled_subscription_relocks_strictly_at_expires_at_even_offline_and_without_grace() {
        let now = 1_766_000_000_000i64;
        let period_end = now + MILLIS_PER_DAY;
        let s = fresh_settings();
        let ent = ProEntitlement {
            allowed: true,
            plan: ProPlan::Pro,
            status: "canceled".to_string(),
            expires_at_epoch_ms: Some(period_end),
            // Even if a stale +7d grace deadline were persisted, canceled MUST NOT inherit grace.
            grace_period_ends_at_epoch_ms: Some(period_end + 7 * MILLIS_PER_DAY),
            ..Default::default()
        };
        s.put_string(KEY_PRO_ENTITLEMENT, &serde_json::to_string(&ent).unwrap());

        // Inside paid period: remains unlocked
        assert_eq!(effective_feature_plan(&s, period_end - 1), ProPlan::Pro);
        assert!(!is_feature_locked(
            ProFeature::MemoryManagement,
            &s,
            period_end - 1
        ));

        // At and after period_end (even inside +7d): relocks all 10 features to Free
        for t in [period_end, period_end + 3 * MILLIS_PER_DAY] {
            assert_eq!(effective_feature_plan(&s, t), ProPlan::Free);
            for f in ALL_FEATURES {
                assert!(
                    is_feature_locked(f, &s, t),
                    "{f:?} must relock once canceled subscription passes expires_at"
                );
            }
            let effective = ent.effective_at(t);
            assert!(!effective.allowed);
            assert_eq!(effective.plan, ProPlan::Free);
            assert_eq!(effective.status, "expired");
        }
    }

    #[test]
    fn active_lite_and_pro_relock_at_expires_at_while_past_due_honors_grace_until_deadline() {
        let now = 1_766_000_000_000i64;
        let period_end = now + MILLIS_PER_DAY;
        let grace_end = period_end + 7 * MILLIS_PER_DAY;

        // Active Lite expires strictly at expires_at_epoch_ms
        let s_lite = fresh_settings();
        let lite = ProEntitlement {
            allowed: true,
            plan: ProPlan::Lite,
            status: "active".to_string(),
            expires_at_epoch_ms: Some(period_end),
            ..Default::default()
        };
        s_lite.put_string(KEY_PRO_ENTITLEMENT, &serde_json::to_string(&lite).unwrap());
        assert!(!is_feature_locked(
            ProFeature::MemoryManagement,
            &s_lite,
            period_end - 1
        ));
        assert!(is_feature_locked(
            ProFeature::MemoryManagement,
            &s_lite,
            period_end
        ));
        assert_eq!(effective_feature_plan(&s_lite, period_end), ProPlan::Free);

        // past_due stays unlocked through grace_period_ends_at_epoch_ms, then relocks
        let s_grace = fresh_settings();
        let grace = ProEntitlement {
            allowed: true,
            plan: ProPlan::Pro,
            status: "past_due".to_string(),
            expires_at_epoch_ms: Some(period_end),
            grace_period_ends_at_epoch_ms: Some(grace_end),
            ..Default::default()
        };
        s_grace.put_string(KEY_PRO_ENTITLEMENT, &serde_json::to_string(&grace).unwrap());
        assert_eq!(
            effective_feature_plan(&s_grace, period_end + 3 * MILLIS_PER_DAY),
            ProPlan::Pro
        );
        assert!(!is_feature_locked(
            ProFeature::MemoryManagement,
            &s_grace,
            grace_end - 1
        ));
        assert_eq!(effective_feature_plan(&s_grace, grace_end), ProPlan::Free);
        assert!(is_feature_locked(
            ProFeature::MemoryManagement,
            &s_grace,
            grace_end
        ));
        assert_eq!(grace.effective_at(grace_end).status, "expired");

        // past_due without an explicit grace deadline falls back to expires_at_epoch_ms
        let grace_no_ext = ProEntitlement {
            allowed: true,
            plan: ProPlan::Pro,
            status: "past_due".to_string(),
            expires_at_epoch_ms: Some(period_end),
            grace_period_ends_at_epoch_ms: None,
            ..Default::default()
        };
        assert!(grace_no_ext.is_allowed_at(period_end - 1));
        assert!(!grace_no_ext.is_allowed_at(period_end));
    }

    #[test]
    fn non_granting_statuses_and_lifetime_unlock_behave_consistently() {
        let now = 1_766_000_000_000i64;
        for bad_status in ["expired", "revoked", "suspended", "on_hold", "none"] {
            let s = fresh_settings();
            let ent = ProEntitlement {
                allowed: true,
                plan: ProPlan::Pro,
                status: bad_status.to_string(),
                expires_at_epoch_ms: Some(now + 30 * MILLIS_PER_DAY),
                ..Default::default()
            };
            s.put_string(KEY_PRO_ENTITLEMENT, &serde_json::to_string(&ent).unwrap());
            assert_eq!(
                effective_feature_plan(&s, now),
                ProPlan::Free,
                "status={bad_status} must fail closed"
            );
            assert!(is_feature_locked(ProFeature::MemoryManagement, &s, now));
        }

        // One-time Lifetime Unlock stays active regardless of horizon timestamp, unless revoked
        let active_unlock = ProEntitlement {
            allowed: true,
            plan: ProPlan::Unlock,
            status: "active".to_string(),
            expires_at_epoch_ms: Some(now - 1000),
            ..Default::default()
        };
        assert!(active_unlock.is_allowed_at(now));

        let revoked_unlock = ProEntitlement {
            status: "revoked".to_string(),
            ..active_unlock
        };
        assert!(!revoked_unlock.is_allowed_at(now));
    }

    #[test]
    fn ultra_plan_resolution_serde_and_feature_unlocks() {
        for (plan, product) in [
            ("gestu_ultra_monthly", ""),
            ("gestu_ultra_yearly", ""),
            ("gestu-ultra-monthly", ""),
            ("gestu-ultra-yearly", ""),
            ("ultra", ""),
            ("", "gestu_ultra_monthly"),
            ("", "gestu_ultra_yearly"),
            ("", "gestu-ultra-monthly"),
            ("", "gestu-ultra-yearly"),
        ] {
            let resolved = ProPlan::from_product_or_plan(plan, product);
            assert_eq!(resolved, ProPlan::Ultra, "plan={plan} product={product}");
            assert!(resolved.is_paid());
            assert_eq!(resolved.model_alias(), ULTRA_MANAGED_MODEL_ALIAS);
            assert_eq!(resolved.model_alias(), "gestu-ultra");
            assert!(resolved.feature_rank() >= ProPlan::Pro.feature_rank());
        }

        // Serde roundtrip
        let ent = ProEntitlement {
            allowed: true,
            plan: ProPlan::Ultra,
            product_id: "gestu_ultra_monthly".to_string(),
            status: "active".to_string(),
            device_limit: 2,
            ..Default::default()
        };
        let json = serde_json::to_string(&ent).unwrap();
        let decoded: ProEntitlement = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.plan, ProPlan::Ultra);

        // Unlocks all 10 ProFeature capabilities and takes precedence over lifetime flag
        let now = 1_766_000_000_000i64;
        let s = fresh_settings();
        s.raw().put_bool(KEY_PRO_LIFETIME_UNLOCKED, true);
        s.put_string(KEY_PRO_ENTITLEMENT, &json);
        assert_eq!(effective_feature_plan(&s, now), ProPlan::Ultra);
        for f in ALL_FEATURES {
            assert!(!is_feature_locked(f, &s, now), "{f:?} must unlock on Ultra");
        }
        assert_eq!(effective_heartbeat_interval_minutes(30, &s, now), 30);
        assert_eq!(custom_task_limit_for_settings(&s, now), usize::MAX);

        // ReasoningEffortScale exposes full low/medium/high/max for gestu-ultra
        let scale = crate::catalog::ReasoningEffortScale::for_service_and_model(
            "meta",
            ULTRA_MANAGED_MODEL_ALIAS,
        );
        assert_eq!(scale, crate::catalog::ReasoningEffortScale::MetaMuseSpark13);
        assert_eq!(scale.max(), Some("max"));
    }

    #[test]
    fn ultra_canceled_relocks_strictly_and_bypasses_stale_pro_quota() {
        let now = chrono::Utc::now().timestamp_millis();
        let period_end = now + MILLIS_PER_DAY;
        let s = fresh_settings();
        let pro = ProManager::new(s.clone(), ProKeyProvisioner::new(Client::new()));
        let meta = service_by_id("meta");

        let ent = ProEntitlement {
            allowed: true,
            plan: ProPlan::Ultra,
            product_id: "gestu_ultra_yearly".to_string(),
            status: "canceled".to_string(),
            expires_at_epoch_ms: Some(period_end),
            grace_period_ends_at_epoch_ms: Some(period_end + 7 * MILLIS_PER_DAY),
            device_limit: 2,
            ..Default::default()
        };
        s.put_string(KEY_PRO_ENTITLEMENT, &serde_json::to_string(&ent).unwrap());
        s.put_string(KEY_PRO_VIRTUAL_KEY, "msk_ultra_live");
        // Simulate stale exhausted Pro quota left over from an upgrade
        let stale_quota = QuotaStatus {
            used_tokens: 15_000_000,
            limit_tokens: 15_000_000,
            ..Default::default()
        };
        s.put_string(KEY_PRO_QUOTA, &serde_json::to_string(&stale_quota).unwrap());

        // Before period_end: Ultra routes even when stale Pro quota looks exhausted
        assert_eq!(
            pro.managed_base_url_for_service_at(&meta, period_end - 1)
                .as_deref(),
            Some(MANAGED_PROXY_BASE_URL)
        );
        let paid_inst = ServiceInstance {
            instance_id: PAID_MANAGED_INSTANCE_ID.into(),
            service_id: MANAGED_SERVICE_ID.into(),
        };
        assert_eq!(pro.display_name_for_instance(&paid_inst), "Gestu Ultra");

        // At period_end: relocks strictly with 0 grace for canceled Ultra
        assert_eq!(effective_feature_plan(&s, period_end), ProPlan::Free);
        assert!(is_feature_locked(
            ProFeature::MemoryManagement,
            &s,
            period_end
        ));
        assert!(
            pro.managed_base_url_for_service_at(&meta, period_end)
                .is_none()
        );
        assert!(pro.virtual_key_at(period_end).is_empty());

        // past_due Ultra honors grace_period_ends_at_epoch_ms then relocks
        let grace_end = period_end + 7 * MILLIS_PER_DAY;
        let grace = ProEntitlement {
            status: "past_due".to_string(),
            grace_period_ends_at_epoch_ms: Some(grace_end),
            ..ent
        };
        s.put_string(KEY_PRO_ENTITLEMENT, &serde_json::to_string(&grace).unwrap());
        assert_eq!(
            effective_feature_plan(&s, period_end + 3 * MILLIS_PER_DAY),
            ProPlan::Ultra
        );
        assert_eq!(effective_feature_plan(&s, grace_end), ProPlan::Free);
    }
}
