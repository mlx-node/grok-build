//! This module fetches the model catalog, caches it, and loads it at startup.

pub mod catalog_cache;
mod endpoint;
mod fetch;
mod manager;
mod model_fetch_auth;
mod prefetch;
mod resolution;
pub(crate) mod task_model_policy;

pub use catalog_cache::scope_hash;
#[cfg(test)]
pub(in crate::agent::remote_config) use catalog_cache::Commit;
#[cfg(test)]
pub(in crate::agent::remote_config) use catalog_cache::{
    CACHE_TTL, CacheAuthMethod, MODELS_CACHE_FILE, evaluate_models_commit,
};
pub(crate) use catalog_cache::{
    ModelGlobSet, ModelsCacheScope, is_campaign_only_flip, resolve_deployment_id,
};
pub(in crate::agent::remote_config) use catalog_cache::{
    FetchStamp, ModelsPrefetch, Persisted, resolve_disk_auth, settings_cache_identity,
};

pub(in crate::agent::remote_config) type ModelsCacheManager =
    catalog_cache::ModelsCacheManager<crate::agent::config::ModelEntry>;
pub(in crate::agent::remote_config) type CacheResult =
    catalog_cache::CacheResult<crate::agent::config::ModelEntry>;

pub(crate) use endpoint::{HttpModelsEndpoint, ModelsEndpoint};
pub(in crate::agent::remote_config) use fetch::fetch_models_uncommitted;
pub(crate) use fetch::prefetch_models_blocking;
pub(crate) use manager::ModelsManager;
pub(crate) use model_fetch_auth::{
    ModelFetchAuth, effective_models_list_url, external_provider_auth, models_fetch_enabled,
    task_model_error_for_catalog,
};
pub(in crate::agent::remote_config) use model_fetch_auth::{
    previous_models_cache_scope, resolve_live_models_cache_scope, resolve_models_cache_scope,
};
pub(in crate::agent::remote_config) use prefetch::resolve_startup_endpoints;
pub(crate) use prefetch::{
    ResolvedModels, fetch_initial_models_blocking, start_initial_models_load,
};
pub(crate) use resolution::{
    allowlist_denied_message, allowlist_excludes_all_message, allowlist_matches_nothing,
    available_models, resolve_catalog_key, resolve_default_model, resolve_model_catalog,
    selectable_catalog_key_for_persisted, validate_selectable,
};

// Re-exports reached only through the manager test module.
#[cfg(test)]
pub(crate) use endpoint::ModelsFetchFuture;
#[cfg(test)]
pub(crate) use fetch::build_prefetched_map;
#[cfg(test)]
pub(crate) use prefetch::resolve_prefetch_inputs_from_parts;
#[cfg(test)]
pub(crate) type ModelsCache = catalog_cache::ModelsCache<crate::agent::config::ModelEntry>;
