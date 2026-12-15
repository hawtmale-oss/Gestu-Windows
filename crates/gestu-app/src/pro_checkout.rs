//! Desktop checkout for monthly Pro and the one-time Pro Unlock.
use crate::state::{AppController, UiNotification};
use gestu_llm::pro::ENTITLEMENT_BASE_URL;
use std::sync::Arc;

/// How Pro is billed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProBilling {
    Monthly,
    Unlock,
}

impl ProBilling {
    /// The plan id the entitlement service's checkout accepts.
    pub fn plan_param(self) -> &'static str {
        match self {
            Self::Monthly => "monthly",
            Self::Unlock => "lifetime",
        }
    }

    /// The price as the pricing page states it (USD).
    pub fn price_label(self) -> &'static str {
        match self {
            Self::Monthly => "$7.99 / month",
            Self::Unlock => "$29.99 once",
        }
    }
}

/// The request body for `POST /checkout/create-session`.
pub fn checkout_request_body(billing: ProBilling) -> serde_json::Value {
    serde_json::json!({
        "plan": billing.plan_param(),
        "utm_source": "gestu-windows",
        "utm_medium": "app",
        "utm_campaign": "desktop-pro",
    })
}

impl AppController {
    /// Opens Stripe checkout for Pro in the browser.
    pub fn start_pro_checkout(self: &Arc<Self>, billing: ProBilling) {
        if self.settings.total_privacy_mode() {
            let _ = self.ui_tx.send(UiNotification::StatusMessage(
                "Total Privacy is on. Online checkout is disabled.".into(),
            ));
            return;
        }
        let this = Arc::clone(self);
        let _ = self.ui_tx.send(UiNotification::StatusMessage(format!(
            "Opening checkout for Gestu Pro ({})…",
            billing.price_label()
        )));
        self.runtime.spawn(async move {
            let url = format!("{ENTITLEMENT_BASE_URL}/checkout/create-session");
            let res = reqwest::Client::new()
                .post(&url)
                .json(&checkout_request_body(billing))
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
    }
}
