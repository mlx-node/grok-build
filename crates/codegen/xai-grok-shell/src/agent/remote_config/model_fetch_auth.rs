//! Auth resolution for `/v1/models` fetching.

use indexmap::IndexMap;

use super::catalog_cache::{CacheAuthMethod, ModelsCacheScope, scope_hash, settings_cache_identity};
use crate::agent::auth_method::read_xai_api_key_env;
use crate::agent::config::{self, ModelEntry};
use crate::remote::{ModelSource, active_model_source};
use xai_grok_login::{AuthMode, GrokAuth, GrokComConfig};

/// Returns an external-provider login (`AuthMode::External`), which the provider issues for the operator's own endpoints.
/// The provider controls the issuer it declares, so the issuer does not change the answer.
pub(crate) fn external_provider_auth(auth: Option<&GrokAuth>) -> Option<&GrokAuth> {
    auth.filter(|a| a.auth_mode == AuthMode::External)
}

/// Resolve the exact `/models` URL that `OaiModelSource` will request for
/// `endpoints` and `fetch_auth`. Policy checks and transport share this helper
/// so they can never disagree on mixed proxy / `xai_api_base_url` configs.
pub(crate) fn effective_models_list_url(
    endpoints: &config::EndpointsConfig,
    fetch_auth: ModelFetchAuth,
) -> String {
    if endpoints.has_custom_endpoint() {
        endpoints.resolve_models_list_url()
    } else if fetch_auth == ModelFetchAuth::ApiKey {
        format!("{}/models", endpoints.xai_api_base_url.trim_end_matches('/'))
    } else {
        endpoints.resolve_models_list_url()
    }
}

/// Whether the models list may be fetched.
/// Non-xAI endpoints (local MLX, LAN hosts, BYOK) always remain enabled even when
/// `Distribution::MLX` withholds `Capability::RemoteFetch` for xAI cloud fetches.
/// `remote_fetch = false` also does not stop an external provider login from reading its own custom models endpoint.
pub(crate) fn models_fetch_enabled(
    endpoints: &config::EndpointsConfig,
    auth: Option<&GrokAuth>,
) -> bool {
    let fetch_auth = ModelFetchAuth::resolve(endpoints, auth.is_some());
    let effective_url = effective_models_list_url(endpoints, fetch_auth);
    !crate::util::is_xai_api_url(&effective_url)
        || (endpoints.has_custom_endpoint() && external_provider_auth(auth).is_some())
        || crate::util::config::resolve_remote_fetch_enabled()
}

/// Credential for `/v1/models` fetching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelFetchAuth {
    Session,
    ApiKey,
    Deployment,
    CustomEndpoint,
}

impl ModelFetchAuth {
    /// Precedence: custom_endpoint, then session, then deployment, then API key.
    pub(crate) fn resolve(endpoints: &config::EndpointsConfig, has_cached_session: bool) -> Self {
        if endpoints.has_custom_endpoint() {
            Self::CustomEndpoint
        } else if has_cached_session {
            Self::Session
        } else if endpoints.deployment_key.is_some() {
            Self::Deployment
        } else if crate::agent::auth_method::has_xai_api_key_env()
            || !xai_grok_config::Distribution::current()
                .allows(xai_grok_config::Capability::AccountLogin)
            || !crate::util::is_xai_api_url(&endpoints.xai_api_base_url)
        {
            Self::ApiKey
        } else {
            Self::Session
        }
    }

    pub(in crate::agent::remote_config) fn cache_auth_method(&self) -> CacheAuthMethod {
        match self {
            Self::CustomEndpoint | Self::ApiKey => CacheAuthMethod::ApiKey,
            Self::Session => CacheAuthMethod::Session,
            Self::Deployment => CacheAuthMethod::Deployment,
        }
    }
}

/// Rows this build caches carry the mlx-node `extra_body` capability and `supportsImages`; tag releases keep one compiled
/// version, so without this mark a catalog cached before them loads as fresh rows that lack them.
const MODELS_CACHE_ROWS: &str = "rows=discovery-base,supports-images";

/// The mark of the build before rows carried `supportsImages`.
const PREVIOUS_MODELS_CACHE_ROWS: &str = "rows=discovery-base";

/// `scope` as the previous build wrote it: same origin and login, that build's mark.
pub(in crate::agent::remote_config) fn previous_models_cache_scope(
    scope: &ModelsCacheScope,
) -> Option<ModelsCacheScope> {
    let origin = scope.origin.strip_suffix(MODELS_CACHE_ROWS)?;
    Some(ModelsCacheScope {
        origin: format!("{origin}{PREVIOUS_MODELS_CACHE_ROWS}"),
        ..scope.clone()
    })
}

pub(in crate::agent::remote_config) fn resolve_models_cache_scope(
    endpoints: &config::EndpointsConfig,
    fetch_auth: ModelFetchAuth,
    auth: Option<&GrokAuth>,
) -> ModelsCacheScope {
    let origin = active_model_source(endpoints, fetch_auth).cache_origin();
    let alpha = endpoints.alpha_test_key.as_deref();
    let identity = match fetch_auth {
        // Session identity matches the settings cache so a session boot keeps
        // hitting its existing entry; the empty fallback (no credential) still
        // misses safely.
        ModelFetchAuth::Session => auth
            .map(|a| settings_cache_identity(a, alpha))
            .unwrap_or_default(),
        ModelFetchAuth::ApiKey => {
            let key = read_xai_api_key_env().unwrap_or_default();
            scope_hash(&["models-api-key", key.as_str(), alpha.unwrap_or("")])
        }
        ModelFetchAuth::Deployment => scope_hash(&[
            "models-deployment",
            endpoints.deployment_key.as_deref().unwrap_or(""),
            alpha.unwrap_or(""),
        ]),
        // Custom endpoints authenticate with `XAI_API_KEY`, else an external provider token.
        // Any other login identity never scopes this cache.
        ModelFetchAuth::CustomEndpoint => {
            match (read_xai_api_key_env(), external_provider_auth(auth)) {
                (Err(_), Some(provider)) => scope_hash(&[
                    "models-custom-endpoint-external",
                    origin.as_str(),
                    settings_cache_identity(provider, alpha).as_str(),
                ]),
                (key, _) => scope_hash(&[
                    "models-custom-endpoint",
                    origin.as_str(),
                    key.unwrap_or_default().as_str(),
                    alpha.unwrap_or(""),
                ]),
            }
        }
    };
    ModelsCacheScope {
        auth_method: fetch_auth.cache_auth_method(),
        origin: format!("{origin}#{MODELS_CACHE_ROWS}"),
        identity,
    }
}

/// Re-resolve the scope for the commit gate under the fetch-time mode (so the
/// origin reflects what was actually fetched), while reading live disk auth
/// for the identity. Re-deriving the mode from live auth would flip the origin
/// (e.g. proxy to api.x.ai) in the just-logged-in / sign-out window and wrongly
/// abandon a good catalog; the identity still owns real credential changes.
pub(in crate::agent::remote_config) fn resolve_live_models_cache_scope(
    fetch_auth: ModelFetchAuth,
    commit_config: Option<&GrokComConfig>,
) -> ModelsCacheScope {
    let endpoints = super::resolve_startup_endpoints();
    let auth = super::resolve_disk_auth(commit_config.cloned());
    resolve_models_cache_scope(&endpoints, fetch_auth, auth.as_ref())
}

pub(crate) fn task_model_error_for_catalog(
    requested: &str,
    available: &IndexMap<String, ModelEntry>,
    is_session_auth: bool,
) -> Option<String> {
    let is_available = |entry: &ModelEntry| entry.info.is_picker_eligible(is_session_auth);
    if config::find_model_by_id(available, requested).is_some_and(&is_available) {
        return None;
    }

    let mut slugs = available
        .iter()
        .filter(|(_, entry)| is_available(entry))
        .map(|(slug, _)| slug.as_str())
        .collect::<Vec<_>>();
    slugs.sort_unstable();
    let guidance = if slugs.is_empty() {
        "No valid model slugs are currently available. Omit `model` to inherit the parent model."
            .to_string()
    } else {
        format!(
            "Valid model slugs: {}. Omit `model` to inherit the parent model.",
            slugs.join(", ")
        )
    };
    Some(format!("Unknown Task.model slug '{requested}'. {guidance}"))
}
