//! 7-day Free-tier in-app feedback questionnaire logic and submission client.

use gestu_llm::pro::{ENTITLEMENT_BASE_URL, ProPlan, effective_feature_plan};
use gestu_storage::{AppSettings, SurveyPromptState};

/// Minimum time elapsed since `first_install_at_ms` before prompting (7 days).
pub const SURVEY_ELIGIBILITY_DELAY_MS: i64 = 7 * 86_400_000;

/// Minimum recorded desktop UI launches before prompting.
pub const SURVEY_MIN_APP_OPENS: i64 = 2;

/// Channel identifier sent to `POST /survey/submit` for direct Windows installs.
pub const SURVEY_CHANNEL: &str = "windows_direct";

/// Page/version tag sent to `POST /survey/submit` (matches the current package version).
pub const SURVEY_PAGE: &str = concat!("windows-", env!("CARGO_PKG_VERSION"));

pub const SURVEY_DEVICE_OPTIONS: &[&str] =
    &["Android", "iPhone / iPad", "Windows", "macOS", "Linux"];

pub const SURVEY_AI_TOOL_OPTIONS: &[&str] = &[
    "Free tools only ($0)",
    "ChatGPT Plus ($20)",
    "Claude Pro ($20)",
    "Gemini Advanced ($20)",
    "Local / BYOK API",
    "Multiple ($30+)",
];

pub const SURVEY_JOB_OPTIONS: &[&str] = &[
    "Daily briefings & reminders",
    "Email & messages",
    "Private / offline AI",
    "Coding & Linux sandbox",
    "Voice assistant",
    "Personal memory / second brain",
];

pub const SURVEY_HESITATION_OPTIONS: &[&str] = &[
    "Not sure if it is worth it yet",
    "Privacy / data trust",
    "Want to test on my device first",
    "Price vs other AI apps",
    "Missing a specific feature",
];

pub const SURVEY_SOURCE_OPTIONS: &[&str] = &[
    "Reddit",
    "Google Search",
    "YouTube / Social",
    "Friend / Word of mouth",
    "GitHub / Hacker News",
];

/// Collected responses from the 5-part feedback questionnaire.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarketSurveyAnswers {
    pub devices: Vec<String>,
    pub devices_note: String,
    pub ai_tools: Vec<String>,
    pub ai_tools_note: String,
    pub primary_job: Option<String>,
    pub primary_job_note: String,
    pub hesitation: Option<String>,
    pub hesitation_note: String,
    pub source: Option<String>,
    pub missing_feature: String,
    pub email: String,
}

/// Pure eligibility predicate for unit testing and UI gating.
///
/// Eligible strictly when:
/// - user is on the Free tier (no active Lite/Pro/Ultra/Lifetime entitlement),
/// - `first_install_at_ms` is recorded and `now_ms - first_install_at_ms >= 7 days`,
/// - `app_opens >= 2`,
/// - Total Privacy Mode is OFF (zero outbound network calls while ON),
/// - `prompt_state == SurveyPromptState::Pending`.
pub fn is_survey_eligible_inputs(
    is_free_tier: bool,
    first_install_at_ms: Option<i64>,
    now_ms: i64,
    app_opens: i64,
    total_privacy_mode: bool,
    prompt_state: SurveyPromptState,
) -> bool {
    if !is_free_tier || total_privacy_mode || prompt_state != SurveyPromptState::Pending {
        return false;
    }
    if app_opens < SURVEY_MIN_APP_OPENS {
        return false;
    }
    let Some(installed_at) = first_install_at_ms.filter(|&ts| ts > 0) else {
        return false;
    };
    now_ms.saturating_sub(installed_at) >= SURVEY_ELIGIBILITY_DELAY_MS
}

/// Checks whether the current persisted settings qualify for the 7-day survey prompt.
pub fn is_survey_eligible(settings: &AppSettings, now_ms: i64) -> bool {
    let is_free_tier = effective_feature_plan(settings, now_ms) == ProPlan::Free;
    is_survey_eligible_inputs(
        is_free_tier,
        settings.first_install_at_ms(),
        now_ms,
        settings.app_opens(),
        settings.total_privacy_mode(),
        settings.survey_prompt_state(),
    )
}

const SURVEY_MAX_ANSWER_CHARS: usize = 600;

fn truncate_chars(value: &str, max_chars: usize) -> String {
    value.trim().chars().take(max_chars).collect()
}

fn format_multi_answer(selected: &[String], note: &str) -> String {
    let mut parts: Vec<String> = selected
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    let trimmed_note = note.trim();
    if !trimmed_note.is_empty() {
        parts.push(trimmed_note.to_string());
    }
    truncate_chars(&parts.join(", "), SURVEY_MAX_ANSWER_CHARS)
}

fn format_single_answer(selected: Option<&str>, note: &str) -> String {
    let primary = selected.map(str::trim).unwrap_or("");
    let trimmed_note = note.trim();
    let combined = match (primary.is_empty(), trimmed_note.is_empty()) {
        (false, false) => format!("{primary} — {trimmed_note}"),
        (false, true) => primary.to_string(),
        (true, false) => trimmed_note.to_string(),
        (true, true) => String::new(),
    };
    truncate_chars(&combined, SURVEY_MAX_ANSWER_CHARS)
}

fn format_discovery_and_wish(source: Option<&str>, missing_feature: &str) -> String {
    let src = source.map(str::trim).unwrap_or("");
    let wish = missing_feature.trim();
    let combined = match (src.is_empty(), wish.is_empty()) {
        (false, false) => format!("Found via: {src} | Missing: {wish}"),
        (false, true) => format!("Found via: {src}"),
        (true, false) => format!("Missing: {wish}"),
        (true, true) => String::new(),
    };
    truncate_chars(&combined, SURVEY_MAX_ANSWER_CHARS)
}

fn insert_non_empty(map: &mut serde_json::Map<String, serde_json::Value>, key: &str, value: &str) {
    let trimmed = value.trim();
    if !trimmed.is_empty() {
        map.insert(
            key.to_string(),
            serde_json::Value::String(trimmed.to_string()),
        );
    }
}

/// Builds the JSON payload for `POST https://entitlements.gestu.ca/survey/submit`.
///
/// Emits the canonical camelCase string fields (`devices`, `currentTools`, `topUseCase`,
/// `biggestHesitation`, `discoveryAndWish`) required by `entitlement-service/src/routes/survey.ts`.
pub fn survey_submit_body(answers: &MarketSurveyAnswers) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert(
        "channel".to_string(),
        serde_json::Value::String(SURVEY_CHANNEL.to_string()),
    );
    map.insert(
        "issue_stripe_coupon".to_string(),
        serde_json::Value::Bool(true),
    );
    map.insert(
        "page".to_string(),
        serde_json::Value::String(SURVEY_PAGE.to_string()),
    );

    map.insert(
        "devices".to_string(),
        serde_json::Value::String(format_multi_answer(&answers.devices, &answers.devices_note)),
    );
    map.insert(
        "currentTools".to_string(),
        serde_json::Value::String(format_multi_answer(
            &answers.ai_tools,
            &answers.ai_tools_note,
        )),
    );
    map.insert(
        "topUseCase".to_string(),
        serde_json::Value::String(format_single_answer(
            answers.primary_job.as_deref(),
            &answers.primary_job_note,
        )),
    );
    map.insert(
        "biggestHesitation".to_string(),
        serde_json::Value::String(format_single_answer(
            answers.hesitation.as_deref(),
            &answers.hesitation_note,
        )),
    );
    map.insert(
        "discoveryAndWish".to_string(),
        serde_json::Value::String(format_discovery_and_wish(
            answers.source.as_deref(),
            &answers.missing_feature,
        )),
    );
    insert_non_empty(&mut map, "email", &answers.email);

    serde_json::Value::Object(map)
}

/// Extracts a single-use promo code from the `/survey/submit` JSON response.
pub fn extract_promo_code(response: &serde_json::Value) -> Option<String> {
    for key in [
        "promo_code",
        "coupon_code",
        "promoCode",
        "couponCode",
        "code",
    ] {
        if let Some(raw) = response.get(key).and_then(|v| v.as_str()) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !trimmed.chars().any(char::is_whitespace) {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Submits the survey to `POST https://entitlements.gestu.ca/survey/submit`.
///
/// Hard-refuses with zero network traffic when `total_privacy_mode` is `true`.
pub async fn submit_survey(
    client: &reqwest::Client,
    answers: &MarketSurveyAnswers,
    total_privacy_mode: bool,
) -> Result<Option<String>, String> {
    if total_privacy_mode {
        return Err("Total Privacy Mode is on. Feedback was not sent.".to_string());
    }
    let url = format!("{ENTITLEMENT_BASE_URL}/survey/submit");
    let body = survey_submit_body(answers);
    let resp = client
        .post(&url)
        .json(&body)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("Could not submit feedback: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!(
            "Could not submit feedback (HTTP {}).",
            resp.status().as_u16()
        ));
    }

    let json = resp
        .json::<serde_json::Value>()
        .await
        .unwrap_or(serde_json::Value::Null);
    Ok(extract_promo_code(&json))
}

impl crate::state::AppController {
    /// Submits the 5-part market survey off the UI thread.
    ///
    /// Hard-refuses with zero outbound network calls when Total Privacy Mode is ON.
    pub fn submit_market_survey(self: &std::sync::Arc<Self>, answers: MarketSurveyAnswers) {
        if self.settings.total_privacy_mode() {
            let _ = self
                .ui_tx
                .send(crate::state::UiNotification::SurveyFinished(Err(
                    "Total Privacy Mode is on. Feedback was not sent.".to_string(),
                )));
            return;
        }
        let this = std::sync::Arc::clone(self);
        self.runtime.spawn(async move {
            let client = reqwest::Client::new();
            let result = submit_survey(&client, &answers, this.settings.total_privacy_mode()).await;
            if let Ok(ref promo) = result {
                this.settings
                    .set_survey_prompt_state(SurveyPromptState::Completed);
                this.settings.set_survey_promo_code(promo.as_deref());
            }
            let _ = this
                .ui_tx
                .send(crate::state::UiNotification::SurveyFinished(result));
            let _ = this.ui_tx.send(crate::state::UiNotification::Refresh);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use gestu_llm::pro::ProEntitlement;
    use gestu_storage::settings::{KEY_PRO_ENTITLEMENT, KEY_PRO_LIFETIME_UNLOCKED};
    use std::sync::Arc;

    const INSTALL_MS: i64 = 1_700_000_000_000;
    const ELIGIBLE_NOW_MS: i64 = INSTALL_MS + SURVEY_ELIGIBILITY_DELAY_MS;

    fn fresh_settings() -> AppSettings {
        AppSettings::new(Arc::new(InMemorySettings::new()))
    }

    #[test]
    fn eligibility_respects_all_guards_and_exact_7_day_boundary() {
        // Exact boundary passes.
        assert!(is_survey_eligible_inputs(
            true,
            Some(INSTALL_MS),
            ELIGIBLE_NOW_MS,
            2,
            false,
            SurveyPromptState::Pending,
        ));
        // 1 ms before 7 days fails.
        assert!(!is_survey_eligible_inputs(
            true,
            Some(INSTALL_MS),
            ELIGIBLE_NOW_MS - 1,
            2,
            false,
            SurveyPromptState::Pending,
        ));
        // Clock rollback fails.
        assert!(!is_survey_eligible_inputs(
            true,
            Some(INSTALL_MS),
            INSTALL_MS - 10_000,
            10,
            false,
            SurveyPromptState::Pending,
        ));
        // Missing or zero install timestamp fails.
        assert!(!is_survey_eligible_inputs(
            true,
            None,
            ELIGIBLE_NOW_MS,
            5,
            false,
            SurveyPromptState::Pending,
        ));
        assert!(!is_survey_eligible_inputs(
            true,
            Some(0),
            ELIGIBLE_NOW_MS,
            5,
            false,
            SurveyPromptState::Pending,
        ));
        // Fewer than 2 opens fails.
        assert!(!is_survey_eligible_inputs(
            true,
            Some(INSTALL_MS),
            ELIGIBLE_NOW_MS,
            1,
            false,
            SurveyPromptState::Pending,
        ));
        // Paid tier fails.
        assert!(!is_survey_eligible_inputs(
            false,
            Some(INSTALL_MS),
            ELIGIBLE_NOW_MS,
            5,
            false,
            SurveyPromptState::Pending,
        ));
        // Total Privacy Mode ON fails.
        assert!(!is_survey_eligible_inputs(
            true,
            Some(INSTALL_MS),
            ELIGIBLE_NOW_MS,
            5,
            true,
            SurveyPromptState::Pending,
        ));
        // Dismissed and Completed states never re-prompt.
        assert!(!is_survey_eligible_inputs(
            true,
            Some(INSTALL_MS),
            ELIGIBLE_NOW_MS,
            5,
            false,
            SurveyPromptState::Dismissed,
        ));
        assert!(!is_survey_eligible_inputs(
            true,
            Some(INSTALL_MS),
            ELIGIBLE_NOW_MS,
            5,
            false,
            SurveyPromptState::Completed,
        ));
    }

    #[test]
    fn eligibility_excludes_every_paid_entitlement_tier() {
        let s = fresh_settings();
        s.set_first_install_at_ms(INSTALL_MS);
        s.set_app_opens(3);
        assert!(is_survey_eligible(&s, ELIGIBLE_NOW_MS));

        // Lifetime unlock
        s.raw().put_bool(KEY_PRO_LIFETIME_UNLOCKED, true);
        assert!(!is_survey_eligible(&s, ELIGIBLE_NOW_MS));
        s.raw().put_bool(KEY_PRO_LIFETIME_UNLOCKED, false);
        assert!(is_survey_eligible(&s, ELIGIBLE_NOW_MS));

        // Active Lite, Pro, Ultra cloud entitlements
        for plan in [ProPlan::Lite, ProPlan::Pro, ProPlan::Ultra] {
            let ent = ProEntitlement {
                allowed: true,
                plan,
                status: "active".into(),
                expires_at_epoch_ms: Some(ELIGIBLE_NOW_MS + 86_400_000),
                ..Default::default()
            };
            s.put_string(KEY_PRO_ENTITLEMENT, &serde_json::to_string(&ent).unwrap());
            assert!(
                !is_survey_eligible(&s, ELIGIBLE_NOW_MS),
                "paid plan {plan:?} must never be eligible for Free-tier survey"
            );
        }

        // Expired paid entitlement falls back to Free and becomes eligible.
        let expired = ProEntitlement {
            allowed: true,
            plan: ProPlan::Pro,
            status: "active".into(),
            expires_at_epoch_ms: Some(ELIGIBLE_NOW_MS - 1_000),
            ..Default::default()
        };
        s.put_string(
            KEY_PRO_ENTITLEMENT,
            &serde_json::to_string(&expired).unwrap(),
        );
        assert!(is_survey_eligible(&s, ELIGIBLE_NOW_MS));

        // Total Privacy Mode blocks eligibility.
        s.set_total_privacy_mode(true);
        assert!(!is_survey_eligible(&s, ELIGIBLE_NOW_MS));
    }

    #[test]
    fn payload_includes_windows_direct_metadata_and_matches_entitlement_survey_contract() {
        let answers = MarketSurveyAnswers {
            devices: vec!["Windows".into(), "Android".into()],
            devices_note: "  ".into(),
            ai_tools: vec!["Local / BYOK API".into()],
            ai_tools_note: "Ollama + OpenRouter".into(),
            primary_job: Some("Private / offline AI".into()),
            primary_job_note: String::new(),
            hesitation: Some("Want to test on my device first".into()),
            hesitation_note: String::new(),
            source: Some("Reddit".into()),
            missing_feature: "  Faster voice wake word  ".into(),
            email: "  user@example.com  ".into(),
        };

        let body = survey_submit_body(&answers);
        assert_eq!(body["channel"], "windows_direct");
        assert_eq!(body["issue_stripe_coupon"], true);
        assert_eq!(body["page"], SURVEY_PAGE);
        assert_eq!(body["devices"], "Windows, Android");
        assert_eq!(body["currentTools"], "Local / BYOK API, Ollama + OpenRouter");
        assert_eq!(body["topUseCase"], "Private / offline AI");
        assert_eq!(body["biggestHesitation"], "Want to test on my device first");
        assert_eq!(
            body["discoveryAndWish"],
            "Found via: Reddit | Missing: Faster voice wake word"
        );
        assert_eq!(body["email"], "user@example.com");

        // Validate against the checked-in cross-platform parity contract.
        let contract: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../parity-contract.json"
        )))
        .expect("parity-contract.json parses");
        let max_len = contract["market_survey"]["max_answer_chars"]
            .as_u64()
            .expect("max_answer_chars") as usize;
        for field in contract["market_survey"]["required_string_fields"]
            .as_array()
            .expect("required_string_fields")
        {
            let key = field.as_str().expect("field string");
            let val = body
                .get(key)
                .and_then(|v| v.as_str())
                .unwrap_or_else(|| panic!("missing required survey string field {key}"));
            assert!(val.chars().count() >= 2, "{key} too short");
            assert!(val.chars().count() <= max_len, "{key} exceeds max length");
        }
        assert!(
            contract["market_survey"]["allowed_channels"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c.as_str() == Some(SURVEY_CHANNEL))
        );
    }

    #[test]
    fn extract_promo_code_handles_expected_response_keys() {
        assert_eq!(
            extract_promo_code(&serde_json::json!({"promo_code": " GESTU10-AB12CD "})),
            Some("GESTU10-AB12CD".into())
        );
        assert_eq!(
            extract_promo_code(&serde_json::json!({"coupon_code": "GESTU10-XY98ZW"})),
            Some("GESTU10-XY98ZW".into())
        );
        assert_eq!(
            extract_promo_code(&serde_json::json!({"promoCode": "GESTU10-123456"})),
            Some("GESTU10-123456".into())
        );
        assert_eq!(extract_promo_code(&serde_json::json!({"ok": true})), None);
        assert_eq!(
            extract_promo_code(&serde_json::json!({"promo_code": "   "})),
            None
        );
        assert_eq!(
            extract_promo_code(&serde_json::json!({"promo_code": "BAD CODE"})),
            None
        );
    }

    #[tokio::test]
    async fn submit_survey_blocks_in_total_privacy_mode_without_network() {
        let client = reqwest::Client::new();
        let answers = MarketSurveyAnswers::default();
        let err = submit_survey(&client, &answers, true)
            .await
            .expect_err("total privacy mode must refuse submission");
        assert!(err.contains("Total Privacy"));
    }
}
