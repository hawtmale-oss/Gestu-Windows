use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::db::lock_recover;
use crate::settings::{AppSettings, KEY_EMAIL_ACCOUNTS, parse_json_or_backup};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailProviderPreset {
    pub provider_name: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_use_tls: bool,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_use_starttls: bool,
    #[serde(default)]
    pub note: String,
}

impl EmailProviderPreset {
    /// Returns whether SMTP on `port` should negotiate STARTTLS (587/25) vs implicit TLS (465).
    pub fn smtp_use_starttls_for(port: u16) -> bool {
        port != 465
    }

    /// Returns whether IMAP on `port` uses implicit TLS (993) vs plain/STARTTLS (143).
    pub fn imap_use_tls_for(port: u16) -> bool {
        port != 143
    }
}

/// Auto-detects IMAP/SMTP server settings based on an email address's domain (matches Kotlin `ServerAutoDetect`).
pub fn detect_email_provider(email: &str) -> Option<EmailProviderPreset> {
    let trimmed = email.trim();
    let domain = trimmed
        .rsplit_once('@')
        .map(|(_, d)| d)
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase();

    match domain.as_str() {
        "gmail.com" | "googlemail.com" => Some(EmailProviderPreset {
            provider_name: "Gmail".into(),
            imap_host: "imap.gmail.com".into(),
            imap_port: 993,
            imap_use_tls: true,
            smtp_host: "smtp.gmail.com".into(),
            smtp_port: 587,
            smtp_use_starttls: true,
            note: "Requires an App Password (myaccount.google.com > Security > 2-Step Verification > App passwords).".into(),
        }),
        "outlook.com" | "hotmail.com" | "live.com" => Some(EmailProviderPreset {
            provider_name: "Outlook".into(),
            imap_host: "outlook.office365.com".into(),
            imap_port: 993,
            imap_use_tls: true,
            smtp_host: "smtp.office365.com".into(),
            smtp_port: 587,
            smtp_use_starttls: true,
            note: String::new(),
        }),
        "icloud.com" | "me.com" | "mac.com" => Some(EmailProviderPreset {
            provider_name: "iCloud".into(),
            imap_host: "imap.mail.me.com".into(),
            imap_port: 993,
            imap_use_tls: true,
            smtp_host: "smtp.mail.me.com".into(),
            smtp_port: 587,
            smtp_use_starttls: true,
            note: "Requires an App-Specific Password (appleid.apple.com > Sign-In and Security > App-Specific Passwords).".into(),
        }),
        "yahoo.com" => Some(EmailProviderPreset {
            provider_name: "Yahoo".into(),
            imap_host: "imap.mail.yahoo.com".into(),
            imap_port: 993,
            imap_use_tls: true,
            smtp_host: "smtp.mail.yahoo.com".into(),
            smtp_port: 587,
            smtp_use_starttls: true,
            note: "Requires an App Password (Yahoo Account Security > Generate app password).".into(),
        }),
        "fastmail.com" => Some(EmailProviderPreset {
            provider_name: "Fastmail".into(),
            imap_host: "imap.fastmail.com".into(),
            imap_port: 993,
            imap_use_tls: true,
            smtp_host: "smtp.fastmail.com".into(),
            smtp_port: 587,
            smtp_use_starttls: true,
            note: String::new(),
        }),
        "zoho.com" => Some(EmailProviderPreset {
            provider_name: "Zoho".into(),
            imap_host: "imap.zoho.com".into(),
            imap_port: 993,
            imap_use_tls: true,
            smtp_host: "smtp.zoho.com".into(),
            smtp_port: 465,
            smtp_use_starttls: false,
            note: String::new(),
        }),
        "aol.com" => Some(EmailProviderPreset {
            provider_name: "AOL".into(),
            imap_host: "imap.aol.com".into(),
            imap_port: 993,
            imap_use_tls: true,
            smtp_host: "smtp.aol.com".into(),
            smtp_port: 587,
            smtp_use_starttls: true,
            note: String::new(),
        }),
        "protonmail.com" | "proton.me" => Some(EmailProviderPreset {
            provider_name: "Proton Bridge".into(),
            imap_host: "127.0.0.1".into(),
            imap_port: 1143,
            imap_use_tls: false,
            smtp_host: "127.0.0.1".into(),
            smtp_port: 1025,
            smtp_use_starttls: false,
            note: "Requires ProtonMail Bridge running locally.".into(),
        }),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailAccountConfig {
    pub id: String,
    #[serde(default)]
    pub label: String,
    pub email: String,
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub provider: String,
    pub imap_host: String,
    pub imap_port: u16,
    #[serde(default = "default_true")]
    pub imap_use_tls: bool,
    pub smtp_host: String,
    pub smtp_port: u16,
    #[serde(default = "default_true")]
    pub smtp_use_starttls: bool,
    #[serde(default)]
    pub is_default: bool,
}

fn default_true() -> bool {
    true
}

/// Password-free summary safe to expose to LLM tool outputs and UI lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailAccountSummary {
    pub id: String,
    pub label: String,
    pub email: String,
    pub username: String,
    pub provider: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_use_tls: bool,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_use_starttls: bool,
    pub is_default: bool,
    pub has_password: bool,
}

impl EmailAccountConfig {
    pub fn to_summary(&self) -> EmailAccountSummary {
        EmailAccountSummary {
            id: self.id.clone(),
            label: self.label.clone(),
            email: self.email.clone(),
            username: self.username.clone(),
            provider: self.provider.clone(),
            imap_host: self.imap_host.clone(),
            imap_port: self.imap_port,
            imap_use_tls: self.imap_use_tls,
            smtp_host: self.smtp_host.clone(),
            smtp_port: self.smtp_port,
            smtp_use_starttls: self.smtp_use_starttls,
            is_default: self.is_default,
            has_password: !self.password.is_empty(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailSyncState {
    pub account_id: String,
    #[serde(default)]
    pub last_seen_uid: u32,
    #[serde(default)]
    pub last_sync_epoch_ms: i64,
    #[serde(default)]
    pub unread_count: u32,
    #[serde(default)]
    pub last_attempt_epoch_ms: i64,
    #[serde(default)]
    pub last_error: Option<String>,
}

const EMAIL_SYNC_STATE_KEY_PREFIX: &str = "email_sync_state_";

/// Encrypted email account store persisted inside `AppSettings` (`KEY_EMAIL_ACCOUNTS`).
pub struct EmailAccountStore {
    settings: AppSettings,
    lock: Mutex<()>,
}

impl EmailAccountStore {
    pub fn new(settings: AppSettings) -> Self {
        Self {
            settings,
            lock: Mutex::new(()),
        }
    }

    pub fn list(&self) -> Vec<EmailAccountConfig> {
        let _g = lock_recover(&self.lock);
        self.read_accounts()
    }

    pub fn list_redacted(&self) -> Vec<EmailAccountSummary> {
        self.list()
            .iter()
            .map(EmailAccountConfig::to_summary)
            .collect()
    }

    pub fn get(&self, id_or_email: &str) -> Option<EmailAccountConfig> {
        let needle = id_or_email.trim();
        if needle.is_empty() {
            return self.default_account();
        }
        self.list().into_iter().find(|a| {
            a.id == needle
                || a.email.eq_ignore_ascii_case(needle)
                || a.label.eq_ignore_ascii_case(needle)
        })
    }

    pub fn default_account(&self) -> Option<EmailAccountConfig> {
        let all = self.list();
        all.iter()
            .find(|a| a.is_default)
            .cloned()
            .or_else(|| all.into_iter().next())
    }

    pub fn upsert(&self, mut config: EmailAccountConfig) -> EmailAccountConfig {
        let _g = lock_recover(&self.lock);
        let mut all = self.read_accounts();
        if config.id.trim().is_empty() {
            config.id = uuid::Uuid::new_v4().to_string();
        }
        if all.is_empty() {
            config.is_default = true;
        } else if config.is_default {
            for acc in &mut all {
                acc.is_default = false;
            }
        }
        if let Some(pos) = all
            .iter()
            .position(|a| a.id == config.id || a.email.eq_ignore_ascii_case(&config.email))
        {
            config.id = all[pos].id.clone();
            all[pos] = config.clone();
        } else {
            all.push(config.clone());
        }
        if !all.iter().any(|a| a.is_default)
            && let Some(first) = all.first_mut()
        {
            first.is_default = true;
            if first.id == config.id {
                config.is_default = true;
            }
        }
        self.write_accounts(&all);
        config
    }

    pub fn remove(&self, id_or_email: &str) -> bool {
        let _g = lock_recover(&self.lock);
        let needle = id_or_email.trim();
        let mut all = self.read_accounts();
        let removed_ids: Vec<String> = all
            .iter()
            .filter(|a| a.id == needle || a.email.eq_ignore_ascii_case(needle))
            .map(|a| a.id.clone())
            .collect();
        let before = all.len();
        all.retain(|a| a.id != needle && !a.email.eq_ignore_ascii_case(needle));
        if all.len() != before {
            if !all.iter().any(|a| a.is_default)
                && let Some(first) = all.first_mut()
            {
                first.is_default = true;
            }
            self.write_accounts(&all);
            for id in removed_ids {
                self.settings
                    .put_string(&format!("{EMAIL_SYNC_STATE_KEY_PREFIX}{id}"), "");
            }
            true
        } else {
            false
        }
    }

    pub fn get_sync_state(&self, account_id: &str) -> EmailSyncState {
        let key = format!("{EMAIL_SYNC_STATE_KEY_PREFIX}{account_id}");
        let raw = self.settings.get_string(&key).unwrap_or_default();
        if raw.trim().is_empty() {
            return EmailSyncState {
                account_id: account_id.to_string(),
                ..Default::default()
            };
        }
        serde_json::from_str::<EmailSyncState>(&raw).unwrap_or_else(|_| EmailSyncState {
            account_id: account_id.to_string(),
            ..Default::default()
        })
    }

    pub fn set_sync_state(&self, state: &EmailSyncState) {
        let key = format!("{EMAIL_SYNC_STATE_KEY_PREFIX}{}", state.account_id);
        if let Ok(json) = serde_json::to_string(state) {
            self.settings.put_string(&key, &json);
        }
    }

    fn read_accounts(&self) -> Vec<EmailAccountConfig> {
        let raw = self.settings.email_accounts_json();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        parse_json_or_backup(
            &raw,
            KEY_EMAIL_ACCOUNTS,
            |k| self.settings.get_string(k),
            |k, v| self.settings.put_string(k, v),
        )
    }

    fn write_accounts(&self, accounts: &[EmailAccountConfig]) {
        if let Ok(json) = serde_json::to_string(accounts) {
            self.settings.set_email_accounts_json(&json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use std::sync::Arc;

    #[test]
    fn corrupt_email_accounts_json_is_backed_up_once() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let backup = "email_accounts_v1.corrupt-backup";
        let store = EmailAccountStore::new(settings.clone());
        // Absent key: default, no backup.
        assert!(store.list().is_empty());
        assert_eq!(settings.get_string(backup), None);

        // Corrupt value: default, exact bytes backed up.
        settings.put_string(KEY_EMAIL_ACCOUNTS, "corrupt-email-accounts!!");
        assert!(store.list().is_empty());
        assert_eq!(
            settings.get_string(backup).as_deref(),
            Some("corrupt-email-accounts!!")
        );

        // Second different corrupt value: backup not overwritten.
        settings.put_string(KEY_EMAIL_ACCOUNTS, "corrupt-again!!");
        assert!(store.list().is_empty());
        assert_eq!(
            settings.get_string(backup).as_deref(),
            Some("corrupt-email-accounts!!")
        );
    }
}
