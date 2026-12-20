//! Provider edits live in one window. Only a validated save publishes them to chat.
use gestu_llm::{catalog::{ApiProtocol, service_by_id}, stream::ServiceCredentials};
use gestu_storage::{models::ServiceInstance, settings::AppSettings};

#[derive(Clone)]
pub(crate) struct ProviderDraft {
    pub instance: ServiceInstance,
    pub fields: ServiceCredentials,
    pub staged: bool,
    selected_at_open: String,
    saved_fields: Option<ServiceCredentials>,
}

impl ProviderDraft {
    pub fn saved(settings: &AppSettings, instance: &ServiceInstance) -> Self {
        let id = &instance.instance_id;
        let fields = ServiceCredentials {
            api_key: settings.instance_api_key(id),
            model_id: settings.instance_effective_model_id(id),
            base_url: settings.instance_base_url(id),
            ..Default::default()
        };
        Self {
            instance: instance.clone(),
            selected_at_open: settings.current_service_id(),
            staged: false,
            saved_fields: Some(fields.clone()),
            fields,
        }
    }

    pub fn stage(settings: &AppSettings, service: &str) -> Self {
        Self {
            instance: ServiceInstance {
                instance_id: settings.generate_instance_id(service),
                service_id: service.into(),
            },
            selected_at_open: settings.current_service_id(),
            staged: true,
            saved_fields: None,
            fields: ServiceCredentials {
                model_id: service_by_id(service).default_model.unwrap_or_default().into(),
                ..Default::default()
            },
        }
    }

    pub fn current(&self, settings: &AppSettings) -> bool {
        if self.selected_at_open != settings.current_service_id() {
            return false;
        }
        let list = settings.configured_service_instances();
        let row = list.iter().find(|i| i.instance_id == self.instance.instance_id);
        let Some(saved) = &self.saved_fields else { return row.is_none() };
        let id = &self.instance.instance_id;
        row == Some(&self.instance)
            && saved.api_key == settings.instance_api_key(id)
            && saved.base_url == settings.instance_base_url(id)
            && saved.model_id == settings.instance_effective_model_id(id)
    }

    fn validate(&self, settings: &AppSettings, discovery: bool) -> Result<(), &'static str> {
        let svc = service_by_id(&self.instance.service_id);
        if svc.id != self.instance.service_id || svc.is_on_device {
            return Err("Choose an available provider.");
        }
        if svc.requires_api_key && self.fields.api_key.trim().is_empty() {
            return Err("Enter your API key first.");
        }
        let base = self.fields.base_url.trim();
        if svc.protocol == ApiProtocol::CliAgent {
            return if base.is_empty() || discovery || settings.total_privacy_mode() {
                Err("Enter a CLI command. Total Privacy must be off to use CLI agents.")
            } else {
                Ok(())
            };
        }
        if !base.is_empty() {
            let valid = (base.starts_with("http://") || base.starts_with("https://"))
                && !base.contains(char::is_whitespace)
                && url::Url::parse(base).is_ok_and(|url| url.has_host()
                    && url.username().is_empty() && url.password().is_none()
                    && url.query().is_none() && url.fragment().is_none());
            if !valid {
                return Err("Enter an HTTP or HTTPS base URL without credentials, query or fragment.");
            }
        }
        if settings.total_privacy_mode() {
            let default = svc.default_base_url();
            if !gestu_llm::engine::is_loopback_url(if base.is_empty() { &default } else { base }) {
                return Err("Total Privacy allows only local providers.");
            }
        }
        if !discovery && self.fields.model_id.trim().is_empty() && svc.default_model.is_none() {
            return Err("Enter a model ID or fetch models and choose one.");
        }
        Ok(())
    }

    pub fn fetch_credentials(&self, settings: &AppSettings) -> Result<ServiceCredentials, &'static str> {
        if !self.current(settings) {
            return Err("The provider changed. Reopen it before fetching models.");
        }
        self.validate(settings, true)?;
        Ok(self.fields.clone())
    }

    pub async fn discover(&self, settings: &AppSettings) -> Result<Vec<gestu_llm::catalog::RemoteModelInfo>, &'static str> {
        let creds = self.fetch_credentials(settings)?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(30))
            .build().map_err(|_| "Could not start model discovery.")?;
        let svc = service_by_id(&self.instance.service_id);
        gestu_llm::catalog::fetch_models(&client, &svc, &creds).await
            .map_err(|_| "Could not fetch models. Check the provider URL and API key.")
    }

    pub fn save(&self, settings: &AppSettings) -> Result<(), &'static str> {
        if !self.current(settings) {
            return Err("The provider changed. Reopen it before saving.");
        }
        self.validate(settings, false)?;
        let id = &self.instance.instance_id;
        settings.set_instance_api_key(id, self.fields.api_key.trim());
        settings.set_instance_model_id(id, self.fields.model_id.trim());
        settings.set_instance_use_custom_model(id, false);
        settings.set_instance_base_url(id, self.fields.base_url.trim());
        if self.staged {
            let mut list = settings.configured_service_instances();
            list.push(self.instance.clone());
            settings.set_service_instance_enabled(id, true);
            settings.set_configured_service_instances(&list);
            settings.set_current_service_id(id);
        }
        Ok(())
    }
}

pub(crate) fn personal_ready(settings: &AppSettings, instance: &ServiceInstance) -> bool {
    ProviderDraft::saved(settings, instance).validate(settings, false).is_ok()
}

pub(crate) fn ordered_instances(
    settings: &AppSettings,
    ready: impl Fn(&ServiceInstance) -> bool,
) -> Vec<ServiceInstance> {
    let current = settings.current_service_id();
    let mut rows = settings.configured_service_instances();
    rows.retain(|i| settings.service_instance_enabled(&i.instance_id) && ready(i));
    rows.sort_by_key(|i| i.instance_id != current);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use std::sync::Arc;

    fn settings() -> AppSettings {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        settings.set_configured_service_instances(&["a", "b"].map(|id| ServiceInstance {
            instance_id: id.into(),
            service_id: "openai".into(),
        }));
        settings.set_current_service_id("a");
        for (id, key, port) in [("a", "fake-a", 8111), ("b", "fake-b", 8222)] {
            settings.set_instance_api_key(id, key);
            settings.set_instance_base_url(id, &format!("http://127.0.0.1:{port}/v1"));
            settings.set_instance_model_id(id, "custom-model");
        }
        settings
    }

    #[tokio::test]
    async fn gemini_discovery_obeys_the_custom_endpoint_and_keeps_keys_out_of_urls() {
        use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        // Every request, including a wrongly addressed one, terminates in this test.
        let client = reqwest::Client::builder().no_proxy()
            .proxy(reqwest::Proxy::all(format!("http://{}", proxy.local_addr().unwrap())).unwrap())
            .build().unwrap();
        let fields = ServiceCredentials {
            api_key: "dummy".into(),
            base_url: "http://localhost:8888/v1beta".into(),
            ..Default::default()
        };
        let receive = async {
            let (mut stream, _) = proxy.accept().await.unwrap();
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") {
                buf.push(stream.read_u8().await.unwrap());
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"models\":[{\"name\":\"models/local\"}]}").await.unwrap();
            String::from_utf8(buf).unwrap()
        };
        let svc = service_by_id("gemini");
        let (response, request) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(gestu_llm::catalog::fetch_models(&client, &svc, &fields), receive)
        }).await.unwrap();
        assert!(request.starts_with("GET http://localhost:8888/v1beta/models HTTP"), "{request}");
        assert!(request.to_lowercase().contains("x-goog-api-key: dummy"));
        assert_eq!(response.unwrap()[0].id, "local");
    }

    #[tokio::test]
    async fn requests_reach_only_the_current_loopback_endpoint_with_its_own_key() {
        use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
        let settings = settings();
        let servers = [
            TcpListener::bind("127.0.0.1:0").await.unwrap(),
            TcpListener::bind("127.0.0.1:0").await.unwrap(),
        ];
        let rows = settings.configured_service_instances();
        for (i, listener) in servers.iter().enumerate() {
            settings.set_instance_base_url(&rows[i].instance_id,
                &format!("http://{}/v1", listener.local_addr().unwrap()));
        }
        let a = ProviderDraft::saved(&settings, &rows[0]);
        settings.set_current_service_id("b");
        let mut b = ProviderDraft::saved(&settings, &rows[1]);
        b.fields.api_key = "unsaved-b".into();
        assert!(a.discover(&settings).await.is_err());
        let receive = async {
            let (mut stream, _) = servers[1].accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"data\":[{\"id\":\"model-b\"}]}").await.unwrap();
            String::from_utf8(request).unwrap()
        };
        let (result, raw) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(b.discover(&settings), receive)
        }).await.unwrap();
        assert!(raw.starts_with("GET /v1/models "));
        assert!(raw.contains("Bearer unsaved-b"));
        assert!(!raw.contains("fake-a"));
        assert!(!raw.contains(&servers[0].local_addr().unwrap().to_string()));
        assert_eq!(result.unwrap()[0].id, "model-b");
        assert_eq!(settings.instance_api_key("b"), "fake-b");
    }

    #[test]
    fn switching_chat_rejects_stale_editor_actions_and_loads_the_other_provider() {
        let settings = settings();
        let instances = settings.configured_service_instances();
        let mut a = ProviderDraft::saved(&settings, &instances[0]);
        a.fields.api_key = "unsaved-a".into();
        settings.set_current_service_id("b");
        assert!(a.fetch_credentials(&settings).is_err());
        assert!(a.save(&settings).is_err());
        let b = ProviderDraft::saved(&settings, &instances[1]);
        let request = b.fetch_credentials(&settings).unwrap();
        assert_eq!(request.api_key, "fake-b");
        assert_eq!(request.base_url, "http://127.0.0.1:8222/v1");
        b.save(&settings).unwrap();
        assert_eq!(settings.instance_api_key("a"), "fake-a");
        assert_eq!(settings.instance_api_key("b"), "fake-b");
    }

    #[test]
    fn replacing_saved_credentials_invalidates_an_older_editor_for_the_same_id() {
        let settings = settings();
        let rows = settings.configured_service_instances();
        let old = ProviderDraft::saved(&settings, &rows[0]);
        settings.set_instance_api_key("a", "rotated");
        assert!(old.fetch_credentials(&settings).is_err());
        assert!(old.save(&settings).is_err());
        assert_eq!(settings.instance_api_key("a"), "rotated");
        let reopened = ProviderDraft::saved(&settings, &rows[0]);
        settings.set_instance_base_url("a", "http://localhost:8999");
        assert!(reopened.fetch_credentials(&settings).is_err());
    }

    #[test]
    fn cancel_and_validation_leave_the_last_selection_intact() {
        let settings = settings();
        let before = settings.configured_service_instances();
        drop(ProviderDraft::stage(&settings, "openai"));
        assert_eq!(settings.configured_service_instances(), before);
        let mut draft = ProviderDraft::stage(&settings, "openai");
        draft.fields.api_key = " ".into();
        assert!(draft.save(&settings).is_err());
        assert!(draft.fetch_credentials(&settings).is_err());
        draft.fields.api_key = " fake-c ".into();
        for bad in ["invalid", "file:///tmp", "https://user@host", "https://", "http://bad host"] {
            draft.fields.base_url = bad.into();
            assert!(draft.save(&settings).is_err());
            assert!(draft.fetch_credentials(&settings).is_err());
        }
        assert_eq!(settings.configured_service_instances(), before);
        assert_eq!(settings.current_service_id(), "a");
        draft.fields.base_url = "http://127.0.0.1:8333/v1".into();
        draft.fields.model_id = "new-model".into();
        draft.save(&settings).unwrap();
        assert_eq!(settings.current_service_id(), "openai");
        assert_eq!(settings.instance_api_key("openai"), "fake-c");
        assert_eq!(settings.configured_service_instances().len(), 3);
        assert!(draft.save(&settings).is_err());
    }

    #[test]
    fn discovery_uses_unsaved_values_before_model_selection_and_honours_privacy() {
        let settings = settings();
        let mut draft = ProviderDraft::stage(&settings, "openai-compatible");
        draft.fields.base_url = "http://localhost:9911/v1".into();
        draft.fields.api_key = "test-key".into();
        let creds = draft.fetch_credentials(&settings).unwrap();
        assert_eq!(creds.base_url, "http://localhost:9911/v1");
        assert_eq!(creds.api_key, "test-key");
        assert!(draft.save(&settings).is_err());
        settings.set_total_privacy_mode(true);
        draft.fields.base_url = "https://example.org".into();
        assert!(draft.fetch_credentials(&settings).is_err());
        draft.fields.base_url = "http://localhost:9911/v1".into();
        draft.fields.api_key.clear();
        draft.fields.model_id = "test".into();
        draft.save(&settings).unwrap();
        assert_eq!(settings.current_service_id(), "openai-compatible");
    }

    #[test]
    fn disabled_and_incomplete_instances_never_lead_or_join_the_queue() {
        let settings = settings();
        let queue = || ordered_instances(&settings, |i| personal_ready(&settings, i));
        settings.set_service_instance_enabled("a", false);
        assert_eq!(queue().iter().map(|i| i.instance_id.as_str()).collect::<Vec<_>>(), ["b"]);
        settings.set_instance_api_key("b", " ");
        assert!(queue().is_empty());
        settings.set_service_instance_enabled("a", true);
        assert_eq!(queue().len(), 1);
        settings.set_instance_base_url("a", "bad-url");
        assert!(queue().is_empty());
    }
}
