//! Gestu Pro on desktop: the only managed-AI option.
//!
//! The Windows app is free to use with the user's own API keys or local models, but it offers no
//! free managed inference: Gestu's managed AI comes with Pro, billed monthly or yearly. Buying opens
//! Stripe checkout (through the entitlement service) in the browser; the welcome page then shows a
//! one-time activation code the user redeems in Settings.

use std::sync::Arc;

use gestu_llm::catalog::service_by_id;
use gestu_llm::pro::{ENTITLEMENT_BASE_URL, is_managed_gateway_url};
use gestu_storage::settings::KEY_FREE_MANAGED_INSTANCE_ID;

use crate::state::{AppController, UiNotification};

/// How Pro is billed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProBilling {
    Monthly,
    Yearly,
}

impl ProBilling {
    /// The plan id the entitlement service's checkout accepts.
    pub fn plan_param(self) -> &'static str {
        match self {
            Self::Monthly => "monthly",
            Self::Yearly => "yearly",
        }
    }

    /// The price as the pricing page states it (USD).
    pub fn price_label(self) -> &'static str {
        match self {
            Self::Monthly => "$14.99 / month",
            Self::Yearly => "$149.99 / year",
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

/// True for a provider row that is the old Gestu Free managed route.
pub fn is_free_tier_row(instance_id: &str, service_id: &str, base_url: &str, free_id: &str) -> bool {
    (!free_id.trim().is_empty() && instance_id == free_id)
        || service_id == "gestu-free"
        || (service_id == "openai-compatible" && is_managed_gateway_url(base_url))
}

impl AppController {
    /// Opens Stripe checkout for Pro in the browser.
    pub fn start_pro_checkout(self: &Arc<Self>, billing: ProBilling) {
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

    /// Removes the old Gestu Free managed route, if an earlier build set one up: desktop has no
    /// free managed inference. Run once at startup.
    pub fn remove_free_tier_rows(&self) {
        let free_id = self
            .settings
            .get_string(KEY_FREE_MANAGED_INSTANCE_ID)
            .unwrap_or_default();
        let mut list = self.settings.configured_service_instances();
        let before = list.len();
        let mut removed = Vec::new();
        list.retain(|i| {
            let base = self.settings.instance_base_url(&i.instance_id);
            let free = is_free_tier_row(&i.instance_id, &i.service_id, &base, &free_id)
                && !service_by_id(&i.service_id).is_on_device;
            if free {
                removed.push(i.instance_id.clone());
            }
            !free
        });
        if list.len() == before {
            return;
        }
        self.settings.set_configured_service_instances(&list);
        for id in &removed {
            self.settings.remove_instance_settings(id);
        }
        self.settings.put_string(KEY_FREE_MANAGED_INSTANCE_ID, "");
        if removed.contains(&self.settings.current_service_id())
            && let Some(first) = list.first()
        {
            self.settings.set_current_service_id(&first.instance_id);
        }
        tracing::info!(count = removed.len(), "removed the retired Gestu Free managed route");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkout_asks_for_the_right_plan() {
        assert_eq!(checkout_request_body(ProBilling::Monthly)["plan"], "monthly");
        assert_eq!(checkout_request_body(ProBilling::Yearly)["plan"], "yearly");
        assert_eq!(ProBilling::Yearly.price_label(), "$149.99 / year");
    }

    #[test]
    fn recognises_free_tier_rows_only() {
        assert!(is_free_tier_row("gestu-free-cloud", "openai-compatible", "", "gestu-free-cloud"));
        assert!(is_free_tier_row("x", "gestu-free", "", ""));
        assert!(!is_free_tier_row("openai-1", "openai", "https://api.openai.com/v1", ""));
        assert!(!is_free_tier_row("custom", "openai-compatible", "http://localhost:1234/v1", ""));
    }
}
