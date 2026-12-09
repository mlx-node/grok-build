//! Reads the model list from an OpenAI-compatible `/v1/models`.
use crate::agent::config::EndpointsConfig;
use crate::agent::remote_config::{ModelFetchAuth, external_provider_auth};
use crate::remote::client::{
    BackendError, FetchModelsResult, parse_remote_model_value, row_base_url,
};
use crate::remote::model_source::ModelSource;
use indexmap::IndexMap;
use serde::Deserialize;
use xai_grok_login::GrokAuth;
use xai_grok_login::backend::{ActiveAuthBackend, AuthBackend};
use xai_grok_shell_base::util::is_xai_api_url;
#[derive(Debug, Deserialize)]
struct ModelsResponse {
    data: Vec<serde_json::Value>,
}
/// Reads `/v1/models` from whichever host the endpoint config resolved to.
pub(crate) struct OaiModelSource {
    endpoint: ListModelsEndpoint,
    inference_base_url: String,
}
impl OaiModelSource {
    pub(crate) fn new(endpoints: &EndpointsConfig, fetch_auth: ModelFetchAuth) -> Self {
        let endpoint = ListModelsEndpoint::from_endpoints(endpoints, fetch_auth);
        let inference_base_url =
            if !endpoints.has_custom_endpoint() && fetch_auth == ModelFetchAuth::ApiKey {
                endpoints.xai_api_base_url.clone()
            } else {
                endpoints.resolve_inference_base_url()
            };
        Self {
            endpoint,
            inference_base_url,
        }
    }
}
impl ModelSource for OaiModelSource {
    fn cache_origin(&self) -> String {
        self.endpoint.url.clone()
    }
    fn fetch(&self, auth: Option<&GrokAuth>) -> Result<FetchModelsResult, BackendError> {
        let client = crate::http::shared_startup_blocking_client();
        tracing::info!("Fetching models from {}", self.endpoint.url);
        let mut request = client.get(&self.endpoint.url);
        match self.endpoint.auth {
            EndpointAuth::ApiKey => {
                // mlx-node fork: non-xAI endpoints (local loopback, LAN MLX hosts,
                // Tailscale, etc.) may ignore auth — send a placeholder bearer when
                // no API key is set so the catalog loads without `XAI_API_KEY` or
                // OAuth. First-party xAI endpoints keep the strict requirement.
                let api_key = match list_fetch_api_key(auth) {
                    Ok(key) => key,
                    Err(err) => {
                        if !is_xai_api_url(&self.endpoint.url) {
                            "mlx-local".to_owned()
                        } else {
                            return Err(err);
                        }
                    }
                };
                request = request.header("Authorization", format!("Bearer {}", api_key));
            }
            EndpointAuth::Session => {
                let auth = auth
                    .filter(|_| ActiveAuthBackend::default().is_xai_authority())
                    .ok_or_else(|| {
                        BackendError::Auth("No auth credentials for cli-chat-proxy".into())
                    })?;
                request = request
                    .header("Authorization", format!("Bearer {}", &auth.key))
                    .header("X-XAI-Token-Auth", "xai-grok-cli")
                    .header("x-userid", &auth.user_id)
                    .header("x-grok-client-version", xai_grok_version::VERSION)
                    .header(
                        crate::http::CLIENT_MODE_HEADER,
                        crate::http::process_client_mode(),
                    );
                if let Some(email) = &auth.email {
                    request = request.header("x-email", email);
                }
            }
        }
        let response = request.send()?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let body = response.text().unwrap_or_default();
            tracing::warn!("Failed to fetch models: {} - {}", status, body);
            return Err(BackendError::RequestFailed { status, body });
        }
        let etag = response
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        // The client follows redirects: the rows speak for the URL that served them, not the one asked
        let served_base_url = list_base_url(response.url().as_str());
        let models_response: ModelsResponse = response.json()?;
        tracing::info!(
            "Fetched {} models from {}",
            models_response.data.len(),
            self.endpoint.url
        );
        let lists_inference_base = served_base_url.is_some()
            && served_base_url
                == reqwest::Url::parse(&self.inference_base_url)
                    .ok()
                    .map(|url| xai_grok_sampler::request_base_url(url.as_str(), &IndexMap::new()));
        let mut models = Vec::with_capacity(models_response.data.len());
        for (idx, value) in models_response.data.into_iter().enumerate() {
            match parse_remote_model_value(&value, &self.inference_base_url) {
                Some(mut model) => {
                    // The image flag speaks for the endpoint that served it or a baseUrl the row names
                    if !lists_inference_base && value.as_object().and_then(row_base_url).is_none() {
                        model.supports_images = None;
                    }
                    model.discovery_base_url.clone_from(&served_base_url);
                    models.push(model);
                }
                None => {
                    tracing::warn!(
                        "Skipping model at index {}: missing required field ('model' or 'context_window') or invalid types",
                        idx
                    )
                }
            }
        }
        Ok(FetchModelsResult { models, etag })
    }
}
/// A grok login session token must not reach a custom models endpoint.
fn list_fetch_api_key(auth: Option<&GrokAuth>) -> Result<String, BackendError> {
    crate::agent::auth_method::read_xai_api_key_env()
        .or_else(|_| {
            external_provider_auth(auth)
                .map(|provider| provider.key.clone())
                .ok_or(std::env::VarError::NotPresent)
        })
        .map_err(|_| {
            BackendError::Auth("No API key for custom models endpoint. Set XAI_API_KEY.".into())
        })
}
/// `url` without the `/models` its path ends in, query kept, as [`xai_grok_sampler::request_base_url`] spells it;
/// else `None`. The rest stays as written, as the sampler sends a configured URL.
fn list_base_url(url: &str) -> Option<String> {
    let url = url.split_once('#').map_or(url, |(url, _fragment)| url);
    let (path, query) = match url.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (url, None),
    };
    let base = path
        .trim_end_matches('/')
        .strip_suffix("/models")?
        .trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    let base = match query {
        Some(query) => format!("{base}?{query}"),
        None => base.to_owned(),
    };
    Some(xai_grok_sampler::request_base_url(&base, &IndexMap::new()))
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndpointAuth {
    ApiKey,
    Session,
}
struct ListModelsEndpoint {
    url: String,
    auth: EndpointAuth,
}
impl ListModelsEndpoint {
    fn from_endpoints(endpoints: &EndpointsConfig, fetch_auth: ModelFetchAuth) -> Self {
        let url = crate::agent::remote_config::effective_models_list_url(endpoints, fetch_auth);
        let auth = if endpoints.has_custom_endpoint() || fetch_auth == ModelFetchAuth::ApiKey {
            EndpointAuth::ApiKey
        } else {
            EndpointAuth::Session
        };
        Self { url, auth }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[serial_test::serial]
    fn models_fetch_endpoint_matches_auth_mode() {
        use crate::agent::config::EndpointsConfig;
        use crate::agent::remote_config::ModelFetchAuth;
        for k in [
            "GROK_CLI_CHAT_PROXY_BASE_URL",
            "GROK_XAI_API_BASE_URL",
            "GROK_MODELS_LIST_URL",
        ] {
            unsafe { std::env::remove_var(k) };
        }
        let cfg = EndpointsConfig::from_config_value(
            &toml::from_str(
                r#"[endpoints]
                    xai_api_base_url = "https://inference.acme-corp.example/xai/v1""#,
            )
            .unwrap(),
        );
        let proxy_models = format!("{}/models", EndpointsConfig::default().proxy_url());
        let session = ListModelsEndpoint::from_endpoints(&cfg, ModelFetchAuth::Session);
        assert_eq!(session.url, proxy_models);
        assert_eq!(session.auth, EndpointAuth::Session);
        let deployment = ListModelsEndpoint::from_endpoints(&cfg, ModelFetchAuth::Deployment);
        assert_eq!(deployment.url, proxy_models);
        assert_eq!(deployment.auth, EndpointAuth::Session);
        let api = ListModelsEndpoint::from_endpoints(&cfg, ModelFetchAuth::ApiKey);
        assert_eq!(api.url, "https://inference.acme-corp.example/xai/v1/models");
        assert_eq!(api.auth, EndpointAuth::ApiKey);
        let default = EndpointsConfig::from_config_value(&toml::Value::Table(Default::default()));
        assert_eq!(
            ListModelsEndpoint::from_endpoints(&default, ModelFetchAuth::ApiKey).url,
            format!("{}/models", EndpointsConfig::default().xai_api_base_url)
        );
        let custom = EndpointsConfig::from_config_value(
            &toml::from_str(
                r#"[endpoints]
                    models_base_url = "https://models.acme.com/v1""#,
            )
            .unwrap(),
        );
        let ep = ListModelsEndpoint::from_endpoints(&custom, ModelFetchAuth::Session);
        assert_eq!(ep.url, "https://models.acme.com/v1/models");
        assert_eq!(ep.auth, EndpointAuth::ApiKey);
    }
    #[test]
    fn the_discovery_base_is_the_list_url_without_its_models_path() {
        for (url, base) in [
            (
                "http://127.0.0.1:8080/v1/models",
                Some("http://127.0.0.1:8080/v1"),
            ),
            (
                "http://127.0.0.1:8080/v1/models/",
                Some("http://127.0.0.1:8080/v1"),
            ),
            (
                "http://127.0.0.1:8080/v1/models?route=text",
                Some("http://127.0.0.1:8080/v1?route=text"),
            ),
            (
                "http://127.0.0.1:8080/v1/models/?route=text#top",
                Some("http://127.0.0.1:8080/v1?route=text"),
            ),
            (
                "http://LOCALHOST:8080/v1/models",
                Some("http://LOCALHOST:8080/v1"),
            ),
            ("https://models.acme.com/catalog.json", None),
            ("https://models.acme.com/catalog?of=/models", None),
            ("/models", None),
        ] {
            assert_eq!(list_base_url(url).as_deref(), base, "{url}");
        }
    }
    /// The rows a real list fetch from `list_url` gives when requests go to `models_base_url`, in a catalog.
    async fn listed_catalog(
        list_url: String,
        models_base_url: String,
    ) -> crate::agent::remote_config::ModelsManager {
        let endpoints = EndpointsConfig::from_config_value(
            &toml::from_str(&format!(
                "[endpoints]\nmodels_list_url = \"{list_url}\"\nmodels_base_url = \"{models_base_url}\""
            ))
            .expect("endpoints toml"),
        );
        let rows = tokio::task::spawn_blocking(move || {
            OaiModelSource::new(&endpoints, ModelFetchAuth::CustomEndpoint).fetch(None)
        })
        .await
        .expect("fetch task")
        .expect("the list fetch succeeds")
        .models;
        let catalog = crate::agent::remote_config::ModelsManager::default();
        for row in rows {
            catalog.insert_test_entry(
                row.model.clone(),
                crate::agent::config::ModelEntry::from_config_entry(&row),
            );
        }
        catalog
    }
    /// A list request redirected to another route is that route's list: its mlx-node rows read `extra_body` there and
    /// say nothing of the route the list was asked at. With no redirect the listed URL reads in any spelling.
    #[tokio::test]
    async fn a_redirected_listing_reads_extra_body_only_on_the_route_that_served_it() {
        use xai_grok_test_support::{MockInferenceServer, MockModelEntry, ScriptedResponse};
        let server = MockInferenceServer::start_with_models(vec![
            MockModelEntry::new("mlx-row")
                .with_api_backend("messages")
                .with_owned_by("mlx-node")
                .with_reasoning_efforts(vec![
                    serde_json::json!({ "value": "high", "label": "High", "default": true }),
                ]),
        ])
        .await
        .expect("mock server");
        let mut redirect = ScriptedResponse::text(302, "");
        redirect.headers.push((
            "location".to_owned(),
            format!("{}/models?route=mlx", server.url()),
        ));
        server.enqueue_response("/v1/models", redirect);
        let asked = format!("{}?route=text", server.url());

        let catalog =
            listed_catalog(format!("{}/models?route=text", server.url()), asked.clone()).await;
        assert_eq!(
            server.request_count_for("/v1/models"),
            2,
            "the list request was redirected"
        );
        assert!(
            !catalog.reads_extra_body_effort("mlx-row", &asked),
            "the route the list was asked at"
        );
        assert!(
            catalog.reads_extra_body_effort("mlx-row", &format!("{}?route=mlx", server.url())),
            "the route that served the list"
        );

        let spelled = server.url().replacen("http://", "HTTP://", 1);
        let catalog = listed_catalog(format!("{spelled}/models"), spelled.clone()).await;
        assert!(
            catalog.reads_extra_body_effort("mlx-row", &spelled),
            "the configured spelling of the URL that served the list"
        );
    }
    #[test]
    #[serial_test::serial]
    fn custom_endpoint_list_fetch_never_sends_the_session_token() {
        use xai_grok_test_support::EnvGuard;
        let _no_key = EnvGuard::unset("XAI_API_KEY");
        let _no_legacy = EnvGuard::unset("GROK_CODE_XAI_API_KEY");
        let err = list_fetch_api_key(Some(&GrokAuth::test_default()))
            .expect_err("a grok login session token must not authenticate a custom endpoint");
        assert!(
            matches!(&err, BackendError::Auth(msg) if msg.contains("Set XAI_API_KEY")),
            "expected the Set XAI_API_KEY auth error, got: {err:?}",
        );
        let cfg = EndpointsConfig::from_config_value(
            &toml::from_str(
                r#"[endpoints]
                    models_base_url = "https://api.x.ai/v1""#,
            )
            .expect("parse the xai-endpoint toml"),
        );
        let source = OaiModelSource::new(&cfg, ModelFetchAuth::CustomEndpoint);
        let err = match source.fetch(Some(&GrokAuth::test_default())) {
            Ok(_) => panic!("fetch to xAI endpoint must fail when no XAI_API_KEY is set"),
            Err(err) => err,
        };
        assert!(
            matches!(&err, BackendError::Auth(msg) if msg.contains("Set XAI_API_KEY")),
            "expected the Set XAI_API_KEY auth error, got: {err:?}",
        );
    }
    #[test]
    #[serial_test::serial]
    fn custom_endpoint_list_fetch_sends_an_external_provider_token_with_any_issuer() {
        use xai_grok_test_support::EnvGuard;
        let _no_key = EnvGuard::unset("XAI_API_KEY");
        let _no_legacy = EnvGuard::unset("GROK_CODE_XAI_API_KEY");
        let xai_issued_external = GrokAuth {
            key: "provider-token".to_owned(),
            auth_mode: xai_grok_login::AuthMode::External,
            oidc_issuer: Some(xai_grok_login::xai_oauth2_issuer().to_owned()),
            ..GrokAuth::test_default()
        };
        let bearer = list_fetch_api_key(Some(&xai_issued_external))
            .expect("an external provider token authenticates the list fetch");
        assert_eq!("provider-token", bearer);
    }
    #[test]
    #[serial_test::serial]
    fn mixed_proxy_and_xai_api_base_policy_matches_effective_url_and_inference_base() {
        use crate::agent::remote_config::models_fetch_enabled;
        use xai_grok_test_support::EnvGuard;
        let _no_proxy = EnvGuard::unset("GROK_CLI_CHAT_PROXY_BASE_URL");
        let _no_xai = EnvGuard::unset("GROK_XAI_API_BASE_URL");
        let _no_models = EnvGuard::unset("GROK_MODELS_BASE_URL");
        let _no_list = EnvGuard::unset("GROK_MODELS_LIST_URL");
        let _no_remote = EnvGuard::unset("GROK_REMOTE_FETCH");

        // Loopback proxy + xAI API base: effective ApiKey URL is api.x.ai -> blocked under MLX.
        let xai_cfg = EndpointsConfig::from_config_value(
            &toml::from_str(
                r#"[endpoints]
                    xai_api_base_url = "https://api.x.ai/v1""#,
            )
            .unwrap(),
        );
        assert!(!models_fetch_enabled(&xai_cfg, None));

        // Prod proxy + LAN API base: effective ApiKey URL is LAN -> allowed, and inference binds to LAN.
        let lan_cfg = EndpointsConfig::from_config_value(
            &toml::from_str(
                r#"[endpoints]
                    cli_chat_proxy_base_url = "https://cli-chat-proxy.grok.com/v1"
                    xai_api_base_url = "http://192.168.1.10:8080/v1""#,
            )
            .unwrap(),
        );
        assert!(models_fetch_enabled(&lan_cfg, None));
        let source = OaiModelSource::new(&lan_cfg, ModelFetchAuth::ApiKey);
        assert_eq!(source.endpoint.url, "http://192.168.1.10:8080/v1/models");
        assert_eq!(source.inference_base_url, "http://192.168.1.10:8080/v1");
    }
}
