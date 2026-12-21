//! Desktop checkout for Gestu Pro, Gestu Ultra, and the one-time Pro Unlock.
use crate::state::{AppController, UiNotification};
use gestu_llm::pro::ENTITLEMENT_BASE_URL;
use std::sync::Arc;

/// How a paid Gestu plan is billed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProBilling {
    LiteMonthly,
    Monthly,
    Unlock,
    UltraMonthly,
    UltraYearly,
}

impl ProBilling {
    /// The plan id the entitlement service's checkout accepts.
    pub fn plan_param(self) -> &'static str {
        match self {
            Self::LiteMonthly => "gestu_lite_monthly",
            Self::Monthly => "monthly",
            Self::Unlock => "lifetime",
            Self::UltraMonthly => "gestu_ultra_monthly",
            Self::UltraYearly => "gestu_ultra_yearly",
        }
    }

    /// Human-readable product name for checkout status messages.
    pub fn product_name(self) -> &'static str {
        match self {
            Self::LiteMonthly => "Gestu Lite",
            Self::Monthly | Self::Unlock => "Gestu Pro",
            Self::UltraMonthly | Self::UltraYearly => "Gestu Ultra",
        }
    }

    /// The price as the pricing page states it (USD).
    pub fn price_label(self) -> &'static str {
        match self {
            Self::LiteMonthly => "$4.99 / month",
            Self::Monthly => "$7.99 / month",
            Self::Unlock => "$29.99 once",
            Self::UltraMonthly => "$14.99 / month",
            Self::UltraYearly => "$149.99 / year",
        }
    }
}

/// The request body for `POST /checkout/create-session`.
#[cfg(test)]
pub fn checkout_request_body(billing: ProBilling) -> serde_json::Value {
    checkout_request_body_with_promo(billing, None)
}

/// The request body for `POST /checkout/create-session`, optionally carrying a promo code.
pub fn checkout_request_body_with_promo(
    billing: ProBilling,
    promo_code: Option<&str>,
) -> serde_json::Value {
    let campaign = match billing {
        ProBilling::LiteMonthly => "desktop-lite",
        ProBilling::Monthly | ProBilling::Unlock => "desktop-pro",
        ProBilling::UltraMonthly | ProBilling::UltraYearly => "desktop-ultra",
    };
    let mut body = serde_json::json!({
        "plan": billing.plan_param(),
        "utm_source": "gestu-windows",
        "utm_medium": "app",
        "utm_campaign": campaign,
    });
    if let Some(code) = promo_code.map(str::trim).filter(|s| !s.is_empty())
        && let Some(obj) = body.as_object_mut()
    {
        obj.insert(
            "promo_code".to_string(),
            serde_json::Value::String(code.to_string()),
        );
    }
    body
}

impl AppController {
    /// Opens Stripe checkout for Pro in the browser.
    pub fn start_pro_checkout(self: &Arc<Self>, billing: ProBilling) {
        self.start_pro_checkout_with_promo(billing, None);
    }

    /// Opens Stripe checkout in the browser, optionally pre-applying a promo code.
    pub fn start_pro_checkout_with_promo(
        self: &Arc<Self>,
        billing: ProBilling,
        promo_code: Option<String>,
    ) {
        if self.settings.total_privacy_mode() {
            let _ = self.ui_tx.send(UiNotification::StatusMessage(
                "Total Privacy is on. Online checkout is disabled.".into(),
            ));
            return;
        }
        let this = Arc::clone(self);
        let promo_trimmed = promo_code
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let label = match promo_trimmed.as_deref() {
            Some(code) => format!(
                "Opening checkout for {} ({}) with code {code}…",
                billing.product_name(),
                billing.price_label()
            ),
            None => format!(
                "Opening checkout for {} ({})…",
                billing.product_name(),
                billing.price_label()
            ),
        };
        let _ = self.ui_tx.send(UiNotification::StatusMessage(label));
        self.runtime.spawn(async move {
            let url = format!("{ENTITLEMENT_BASE_URL}/checkout/create-session");
            let payload = checkout_request_body_with_promo(billing, promo_trimmed.as_deref());
            let res = reqwest::Client::new()
                .post(&url)
                .json(&payload)
                .timeout(std::time::Duration::from_secs(20))
                .send()
                .await;
            let msg = match res {
                Ok(resp) if resp.status().is_success() => {
                    match resp.json::<serde_json::Value>().await {
                        Ok(v) => match v.get("checkout_url").and_then(|u| u.as_str()) {
                            Some(link) if link.starts_with("https://") => {
                                let _ = this.ui_tx.send(UiNotification::OpenUrl(link.to_string()));
                                "Checkout opened in your browser. After paying, paste the activation code here.".to_string()
                            }
                            _ => "Checkout could not start: the store sent no link.".to_string(),
                        },
                        Err(e) => format!("Checkout could not start: {e}"),
                    }
                }
                Ok(resp) => format!("Checkout could not start (HTTP {}).", resp.status().as_u16()),
                Err(e) => format!("Checkout could not start: {e}"),
            };
            let _ = this.ui_tx.send(UiNotification::StatusMessage(msg));
            let _ = this.ui_tx.send(UiNotification::Refresh);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkout_asks_for_the_right_plan() {
        assert_eq!(
            checkout_request_body(ProBilling::Monthly)["plan"],
            "monthly"
        );
        assert_eq!(
            checkout_request_body(ProBilling::Unlock)["plan"],
            "lifetime"
        );
        assert_eq!(ProBilling::Unlock.price_label(), "$29.99 once");
        assert_eq!(ProBilling::Monthly.price_label(), "$7.99 / month");
        assert_eq!(
            checkout_request_body(ProBilling::UltraMonthly)["plan"],
            "gestu_ultra_monthly"
        );
        assert_eq!(
            checkout_request_body(ProBilling::UltraYearly)["plan"],
            "gestu_ultra_yearly"
        );
        assert_eq!(
            checkout_request_body(ProBilling::UltraMonthly)["utm_campaign"],
            "desktop-ultra"
        );
        assert_eq!(
            checkout_request_body(ProBilling::UltraYearly)["utm_campaign"],
            "desktop-ultra"
        );
        assert_eq!(ProBilling::UltraMonthly.price_label(), "$14.99 / month");
        assert_eq!(ProBilling::UltraYearly.price_label(), "$149.99 / year");
        assert_eq!(ProBilling::UltraMonthly.product_name(), "Gestu Ultra");
        assert_eq!(ProBilling::UltraYearly.product_name(), "Gestu Ultra");
        assert_eq!(
            checkout_request_body(ProBilling::LiteMonthly)["plan"],
            "gestu_lite_monthly"
        );
        assert_eq!(
            checkout_request_body(ProBilling::LiteMonthly)["utm_campaign"],
            "desktop-lite"
        );
        assert_eq!(ProBilling::LiteMonthly.price_label(), "$4.99 / month");
        assert_eq!(ProBilling::LiteMonthly.product_name(), "Gestu Lite");
        assert!(
            checkout_request_body(ProBilling::Monthly)
                .get("promo_code")
                .is_none()
        );
        assert!(
            checkout_request_body_with_promo(ProBilling::Monthly, Some("   "))
                .get("promo_code")
                .is_none()
        );
        assert_eq!(
            checkout_request_body_with_promo(ProBilling::UltraMonthly, Some(" GESTU10-ABC123 "))["promo_code"],
            "GESTU10-ABC123"
        );
    }
}
