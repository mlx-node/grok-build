//! Disk cache, scope validation, and startup prefetch for the `/v1/models` catalog.

mod backend;
mod cache;
mod prefetch;
mod validation;

pub(crate) use backend::{
    ModelsPrefetch, fetch_catalog, prefetch_catalog_blocking,
};
#[cfg(test)]
pub(crate) use cache::{CACHE_TTL, MODELS_CACHE_FILE, ModelsCache};
pub(crate) use cache::ModelsCacheManager;
pub(crate) use prefetch::{
    InitialModelsLoad, fetch_catalog_blocking, run_catalog_prefetch, start_catalog_load,
};
pub use validation::scope_hash;
pub(crate) use validation::{
    CacheAuthMethod, ModelGlobSet, ModelsCacheScope, is_campaign_only_flip,
};
#[cfg(test)]
pub(crate) use validation::evaluate_models_commit;

use xai_grok_login::{AuthManager, AuthMode, GrokAuth, GrokComConfig};

/// How far a successful live fetch may be applied.
pub(crate) enum Commit {
    /// Origin, policy, and identity are all current.
    CacheAndServe,
    /// Origin and policy are current, but the identity is not saved to disk yet.
    /// The caller serves the value for this boot without writing the cache.
    ServeInMemory,
    /// A policy repair is still running.
    #[cfg(test)]
    Retry,
    /// The origin or policy changed for good.
    Abandon,
}

pub(crate) fn resolve_disk_auth(grok_com_config: Option<GrokComConfig>) -> Option<GrokAuth> {
    let grok_home = xai_dirs::grok_home();
    AuthManager::new_with_proxy_base_url(
        &grok_home,
        grok_com_config.unwrap_or_default(),
        xai_grok_config::EndpointsConfig::from_effective_config().proxy_url(),
    )
    .current()
}

/// A hash of the account that stays the same when the bearer token refreshes.
/// The issuer and auth mode separate accounts that share ids across identity providers.
pub(crate) fn settings_cache_identity(auth: &GrokAuth, alpha_test_key: Option<&str>) -> String {
    let principal = if auth.user_id.is_empty() {
        auth.key.as_str()
    } else {
        auth.user_id.as_str()
    };
    let auth_mode = match auth.auth_mode {
        AuthMode::WebLogin => "web_login",
        AuthMode::Oidc => "oidc",
        AuthMode::External => "external",
        AuthMode::ApiKey => "api_key",
    };
    scope_hash(&[
        principal,
        auth.team_id.as_deref().unwrap_or(""),
        auth.organization_id.as_deref().unwrap_or(""),
        auth.oidc_issuer.as_deref().unwrap_or(""),
        auth_mode,
        alpha_test_key.unwrap_or(""),
    ])
}

/// Derive a deterministic deployment UUID from a configured deployment key.
pub(crate) fn resolve_deployment_id(deployment_key: Option<&str>) -> Option<String> {
    deployment_key
        .filter(|k| !k.is_empty())
        .map(xai_grok_telemetry::config::deployment_id_from_key)
}
