//! In-memory model catalog: fetch, refresh, resolution, and selection.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use indexmap::IndexMap;
use parking_lot::RwLock;

use xai_acp_lib::acp;

use super::{
    CacheResult, FetchStamp, HttpModelsEndpoint, ModelFetchAuth, ModelsCacheManager,
    ModelsCacheScope, ModelsEndpoint, ModelsPrefetch, Persisted, allowlist_excludes_all_message,
    allowlist_matches_nothing, available_models, is_campaign_only_flip, models_fetch_enabled,
    previous_models_cache_scope, resolve_catalog_key, resolve_default_model, resolve_model_catalog,
    resolve_models_cache_scope, task_model_error_for_catalog, validate_selectable,
};
use crate::agent::config::{self, ModelEntry, resolve_credentials, sampling_config_for_model};
use crate::agent::remote_config::task_model_policy::{
    CatalogAuthority, EligibleTaskModel, TaskModelCatalogSnapshot,
};
use crate::sampling::SamplerConfig as SamplingConfig;
use xai_grok_login::{AuthManager, GrokAuth, GrokComConfig};
use xai_grok_sampling_types::{ReasoningEffort, ReasoningEffortOption};

#[derive(Clone)]
pub struct ModelsManager {
    inner: Arc<Inner>,
}

/// Progress of the first real-catalog load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CatalogProgress {
    Pending,
    Failed,
    Ready,
}

/// Catalog fields written together under one lock, so readers never see a torn mix.
#[derive(Default)]
struct CatalogState {
    prefetched: Option<IndexMap<String, ModelEntry>>,
    models: IndexMap<String, ModelEntry>,
    etag: Option<String>,
    /// Gates whether the apply path reselects the default (first real catalog)
    has_fetched_real_catalog: bool,
    /// The rows are the previous build's: they rule model policy as a fetched catalog does, but their image flags and
    /// `extra_body` effort wait for a fetch.
    route_capabilities_pending: bool,
    /// `allowed_models` matched nothing; the prompt path blocks instead.
    allowlist_excludes_all: bool,
    /// Where and when the rows were fetched; `None` when not known.
    stamp: Option<CatalogStamp>,
}

/// The login and endpoint rows were fetched for, and when that fetch was sent.
#[derive(Clone, PartialEq)]
struct CatalogStamp {
    scope: ModelsCacheScope,
    fetched: FetchStamp,
}

struct Inner {
    catalog: RwLock<CatalogState>,
    /// Held by a config reload, a disk-cache reload and a fetch commit while each reads the config and the rows and
    /// writes the catalog as one. Never held across disk I/O: cache reads and writes run outside it, and what they
    /// found is checked against the rows in use once they end.
    catalog_update: tokio::sync::Mutex<()>,
    current_model_id: RwLock<acp::ModelId>,
    current_reasoning_effort: RwLock<Option<ReasoningEffort>>,
    auth_manager: Arc<AuthManager>,
    cfg: RwLock<config::Config>,
    fetch_auth: RwLock<ModelFetchAuth>,
    gateway: RwLock<Option<xai_acp_lib::AcpAgentGatewaySender>>,
    cache: ModelsCacheManager,
    endpoint: Arc<dyn ModelsEndpoint>,
    /// Guard to prevent overlapping retry loops.
    retry_in_flight: AtomicBool,
    /// Single-flight for the etag-triggered background refresh (`spawn_fetch`).
    refresh_in_flight: AtomicBool,
    fetches_in_flight: AtomicUsize,
    /// Model-switch signal: a generation counter bumped when the current model id changes.
    model_switch_watch: tokio::sync::watch::Sender<u64>,
    /// Progress of the first real-catalog load, watched by bounded waits.
    catalog_progress: tokio::sync::watch::Sender<CatalogProgress>,
    /// Set once the user explicitly picks a model (`/model`); guards the first-catalog reselect from clobbering that choice.
    user_selected_model: AtomicBool,
    /// Runs once after [`ModelsManager::refresh_if_new_etag`] matched the ETag, before it renews anything.
    #[cfg(test)]
    etag_matched: parking_lot::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

/// Clears an in-flight flag on drop so a panicking task can't wedge future refreshes.
struct RetryInFlightGuard(Arc<Inner>);
impl Drop for RetryInFlightGuard {
    fn drop(&mut self) {
        self.0.retry_in_flight.store(false, Ordering::Release);
    }
}
struct RefreshInFlightGuard(Arc<Inner>);
impl Drop for RefreshInFlightGuard {
    fn drop(&mut self) {
        self.0.refresh_in_flight.store(false, Ordering::Release);
    }
}

/// One fetch attempt (or retry sequence), counted for bounded waiters.
/// Begin before spawning the task; beginning supersedes an earlier `Failed`.
struct FetchAttemptGuard {
    inner: Arc<Inner>,
}
impl FetchAttemptGuard {
    fn begin(inner: &Arc<Inner>) -> Self {
        // Count first: a waiter that sees `Pending` must also see the attempt.
        inner.fetches_in_flight.fetch_add(1, Ordering::AcqRel);
        inner.catalog_progress.send_if_modified(|p| {
            let supersede = *p == CatalogProgress::Failed;
            if supersede {
                *p = CatalogProgress::Pending;
            }
            supersede
        });
        Self {
            inner: inner.clone(),
        }
    }
}
impl Drop for FetchAttemptGuard {
    fn drop(&mut self) {
        if self.inner.fetches_in_flight.fetch_sub(1, Ordering::AcqRel) > 1 {
            return;
        }
        // Last attempt out with no outcome: latch so waiters return
        if self.inner.fetches_in_flight.load(Ordering::Acquire) > 0 {
            return;
        }
        self.inner.catalog_progress.send_if_modified(|p| {
            let unresolved = *p == CatalogProgress::Pending;
            if unresolved {
                *p = CatalogProgress::Failed;
            }
            unresolved
        });
    }
}

impl Default for ModelsManager {
    fn default() -> Self {
        let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
        Self::new(
            None,
            IndexMap::new(),
            acp::ModelId::new("default"),
            auth_manager,
            config::Config::default(),
        )
    }
}

/// Builder for [`ModelsManager`]; transport and disk cache default to production (tests override them).
pub(crate) struct ModelsManagerBuilder {
    prefetched: Option<IndexMap<String, ModelEntry>>,
    models: IndexMap<String, ModelEntry>,
    current_model_id: acp::ModelId,
    auth_manager: Arc<AuthManager>,
    cfg: config::Config,
    endpoint: Arc<dyn ModelsEndpoint>,
    cache: ModelsCacheManager,
}

impl ModelsManagerBuilder {
    pub(crate) fn new(
        prefetched: Option<IndexMap<String, ModelEntry>>,
        models: IndexMap<String, ModelEntry>,
        current_model_id: acp::ModelId,
        auth_manager: Arc<AuthManager>,
        cfg: config::Config,
    ) -> Self {
        Self {
            prefetched,
            models,
            current_model_id,
            auth_manager,
            cfg,
            endpoint: Arc::new(HttpModelsEndpoint),
            cache: ModelsCacheManager::new(),
        }
    }

    pub(crate) fn endpoint(mut self, endpoint: Arc<dyn ModelsEndpoint>) -> Self {
        self.endpoint = endpoint;
        self
    }

    pub(crate) fn cache(mut self, cache: ModelsCacheManager) -> Self {
        self.cache = cache;
        self
    }

    pub(crate) fn build(self) -> ModelsManager {
        let has_session = self.auth_manager.current_or_expired().is_some();
        let fetch_auth = ModelFetchAuth::resolve(&self.cfg.endpoints, has_session);
        let current_reasoning_effort = self.cfg.models.default_reasoning_effort;
        ModelsManager {
            inner: Arc::new(Inner {
                catalog: RwLock::new(CatalogState {
                    prefetched: self.prefetched,
                    allowlist_excludes_all: allowlist_matches_nothing(&self.cfg, &self.models),
                    models: self.models,
                    ..Default::default()
                }),
                catalog_update: tokio::sync::Mutex::new(()),
                current_model_id: RwLock::new(self.current_model_id),
                current_reasoning_effort: RwLock::new(current_reasoning_effort),
                auth_manager: self.auth_manager,
                cfg: RwLock::new(self.cfg),
                fetch_auth: RwLock::new(fetch_auth),
                gateway: RwLock::new(None),
                cache: self.cache,
                endpoint: self.endpoint,
                retry_in_flight: AtomicBool::new(false),
                refresh_in_flight: AtomicBool::new(false),
                fetches_in_flight: AtomicUsize::new(0),
                model_switch_watch: tokio::sync::watch::channel(0u64).0,
                catalog_progress: tokio::sync::watch::channel(CatalogProgress::Pending).0,
                user_selected_model: AtomicBool::new(false),
                #[cfg(test)]
                etag_matched: Default::default(),
            }),
        }
    }
}

impl ModelsManager {
    pub(crate) fn new(
        prefetched: Option<IndexMap<String, ModelEntry>>,
        models: IndexMap<String, ModelEntry>,
        current_model_id: acp::ModelId,
        auth_manager: Arc<AuthManager>,
        cfg: config::Config,
    ) -> Self {
        ModelsManagerBuilder::new(prefetched, models, current_model_id, auth_manager, cfg).build()
    }

    pub(crate) fn subscribe_model_switch(&self) -> tokio::sync::watch::Receiver<u64> {
        self.inner.model_switch_watch.subscribe()
    }

    /// Cheap snapshot of the current model-switch generation, for the laziness-check poll loop.
    pub(crate) fn model_switch_generation(&self) -> u64 {
        *self.inner.model_switch_watch.borrow()
    }

    /// With no models available, the current model is the built-in default.
    pub(crate) fn from_config(
        cfg: &config::Config,
        prefetched_models: Option<IndexMap<String, ModelEntry>>,
        auth_manager: Arc<AuthManager>,
    ) -> Result<Self, String> {
        Self::from_config_with(
            cfg,
            prefetched_models,
            auth_manager,
            ModelsCacheManager::new(),
            Arc::new(HttpModelsEndpoint),
        )
    }

    fn from_config_with(
        cfg: &config::Config,
        prefetched_models: Option<IndexMap<String, ModelEntry>>,
        auth_manager: Arc<AuthManager>,
        cache: ModelsCacheManager,
        endpoint: Arc<dyn ModelsEndpoint>,
    ) -> Result<Self, String> {
        let has_session = auth_manager.current_or_expired().is_some();
        let is_session_auth = auth_manager
            .current_or_expired()
            .is_some_and(|a| a.is_session_auth());
        let fetch_auth = ModelFetchAuth::resolve(&cfg.endpoints, has_session);
        let scope = resolve_models_cache_scope(
            &cfg.endpoints,
            fetch_auth,
            auth_manager.current_or_expired().as_ref(),
        );
        let mut cached_etag = None;
        let mut cached_stamp = None;
        let mut route_capabilities_pending = false;
        let prefetched_models = prefetched_models.or_else(|| {
            if let Some(cached) = cache.load_fresh(&scope) {
                cached_etag = cached.etag;
                cached_stamp = Some(CatalogStamp {
                    scope: scope.clone(),
                    fetched: cached.fetched,
                });
                return Some(cached.models);
            }
            // The previous build's rows never carried `supportsImages` and bound the `extra_body` effort to the list
            // URL it asked, not the one that served the list. They serve with both unknown until a fetch replaces them.
            let mut models = cache
                .load_fresh(&previous_models_cache_scope(&scope)?)?
                .models;
            for entry in models.values_mut() {
                entry.info.supports_images = None;
                entry.info.discovery_base_url = None;
            }
            route_capabilities_pending = true;
            Some(models)
        });
        let has_prefetched = prefetched_models.is_some();
        let catalog = resolve_model_catalog(cfg, prefetched_models.clone());

        // Only against a real catalog. A fleet pin on built-ins-only (custom endpoint, cold cache) would reject a valid policy before the first fetch. The catalog still marks unselectable entries; this check runs after prefetch / cache.
        if has_prefetched {
            validate_selectable(cfg, &catalog)?;
        }

        let (current_model_key, current_model, model_source) =
            resolve_default_model(cfg, &catalog, is_session_auth);

        tracing::info!(
            model_id = %current_model.model,
            source = %model_source,
            "default model resolved"
        );

        let current_model_id = acp::ModelId::new(Arc::from(current_model_key));

        let mgr = ModelsManagerBuilder::new(
            prefetched_models,
            catalog,
            current_model_id,
            auth_manager,
            cfg.clone(),
        )
        .cache(cache)
        .endpoint(endpoint)
        .build();
        if has_prefetched {
            let mut cat = mgr.inner.catalog.write();
            cat.has_fetched_real_catalog = true;
            cat.route_capabilities_pending = route_capabilities_pending;
            // With the etag, the first check renews instead of refetching.
            cat.etag = cached_etag;
            cat.stamp = cached_stamp;
            mgr.inner
                .catalog_progress
                .send_replace(CatalogProgress::Ready);
        }
        Ok(mgr)
    }

    pub(crate) fn set_gateway(&self, gateway: xai_acp_lib::AcpAgentGatewaySender) {
        *self.inner.gateway.write() = Some(gateway);
    }

    /// Swap config, rebuild catalog, and reselect the model.
    pub(crate) async fn apply_config(&self, new_config: config::Config) {
        if let Err(e) = new_config.validate_model_filters() {
            tracing::error!(error = %e, "ignoring config reload: invalid model filters");
            return;
        }
        let _update = self.inner.catalog_update.lock().await;
        let prefetched = self.inner.catalog.read().prefetched.clone();
        let new_catalog = resolve_model_catalog(&new_config, prefetched);
        let has_real_catalog = self.inner.catalog.read().has_fetched_real_catalog;
        if has_real_catalog && let Err(e) = validate_selectable(&new_config, &new_catalog) {
            tracing::error!(error = %e, "ignoring config reload: allowed_models excludes all models");
            return;
        }

        let (old_preferred, old_default_is_campaign) = {
            let cfg = self.inner.cfg.read();
            (
                cfg.models.default.clone(),
                cfg.models.default_is_campaign_driven,
            )
        };
        let new_preferred = new_config.models.default.clone();
        let has_session = self.inner.auth_manager.current_or_expired().is_some();
        *self.inner.fetch_auth.write() =
            ModelFetchAuth::resolve(&new_config.endpoints, has_session);
        *self.inner.cfg.write() = new_config.clone();
        {
            let mut cat = self.inner.catalog.write();
            if has_real_catalog {
                cat.allowlist_excludes_all = allowlist_matches_nothing(&new_config, &new_catalog);
            }
            cat.models = new_catalog;
        }

        let preferred_changed = new_preferred != old_preferred && new_preferred.is_some();
        let mut campaign_defaults = std::collections::HashSet::new();
        if new_config.models.default_is_campaign_driven
            && let Some(d) = &new_preferred
        {
            campaign_defaults.insert(d.clone());
        }
        if old_default_is_campaign && let Some(d) = &old_preferred {
            campaign_defaults.insert(d.clone());
        }
        let campaign_only_flip =
            is_campaign_only_flip(&old_preferred, &new_preferred, &campaign_defaults);
        let current_still_ok = {
            let cat = self.inner.catalog.read();
            let models = &cat.models;
            let cur = self.inner.current_model_id.read();
            models
                .get(cur.0.as_ref())
                .is_some_and(|e| e.info.user_selectable)
        };
        if preferred_changed && !(campaign_only_flip && current_still_ok) {
            self.reselect_default_model(&new_config);
        } else {
            self.reselect_current_model_if_missing(&new_config);
        }

        self.notify_models_updated();
    }

    /// [`Self::apply_config`] plus an unconditional default re-resolve, for remote-settings arrival while no session exists.
    pub(crate) async fn apply_config_reselecting_default(&self, new_config: config::Config) {
        self.apply_config(new_config.clone()).await;
        self.reselect_default_model(&new_config);
        self.notify_models_updated();
    }

    pub fn models(&self) -> IndexMap<String, ModelEntry> {
        self.inner.catalog.read().models.clone()
    }

    /// One name without cloning the catalog, for callers on a hot path.
    pub fn display_name(&self, id: &str) -> Option<String> {
        self.inner
            .catalog
            .read()
            .models
            .get(id)
            .and_then(|entry| entry.info.name.clone())
    }

    pub fn endpoints(&self) -> config::EndpointsConfig {
        self.inner.cfg.read().endpoints.clone()
    }

    /// [`models_fetch_enabled`] for this manager's endpoints and current login.
    pub(crate) fn is_models_fetch_enabled(&self) -> bool {
        models_fetch_enabled(
            &self.inner.cfg.read().endpoints,
            self.inner.auth_manager.current_or_expired().as_ref(),
        )
    }

    /// Does the current credential grant access to OAuth-only models?
    fn is_session_auth(&self) -> bool {
        self.inner
            .auth_manager
            .current_or_expired()
            .is_some_and(|a| a.is_session_auth())
    }

    /// The picker projection of the catalog (`ModelInfo::is_picker_eligible`) in ACP wire form.
    pub fn available(&self) -> IndexMap<acp::ModelId, acp::ModelInfo> {
        let is_session_auth = self.is_session_auth();
        available_models(&self.inner.catalog.read().models, is_session_auth)
    }

    pub(crate) fn task_model_error(&self, requested: &str) -> Option<String> {
        let is_session_auth = self.is_session_auth();
        let cat = self.inner.catalog.read();
        let models = &cat.models;
        task_model_error_for_catalog(requested, models, is_session_auth)
    }

    /// One lock read, so ids, families, and the fetch state come from one catalog generation.
    pub(crate) fn task_model_catalog_snapshot(
        &self,
        remote_fetch_enabled: bool,
    ) -> TaskModelCatalogSnapshot {
        let is_session_auth = self.is_session_auth();
        let cat = self.inner.catalog.read();
        TaskModelCatalogSnapshot {
            eligible: cat
                .models
                .iter()
                .filter(|(_, e)| e.info.is_picker_eligible(is_session_auth))
                .map(|(id, e)| EligibleTaskModel {
                    id: id.clone(),
                    model_family: e.info.model_family.clone(),
                })
                .collect(),
            authority: if cat.has_fetched_real_catalog || !remote_fetch_enabled {
                CatalogAuthority::Complete
            } else {
                CatalogAuthority::Provisional
            },
        }
    }

    pub fn current_model_id(&self) -> acp::ModelId {
        self.inner.current_model_id.read().clone()
    }

    pub(crate) fn set_current_model_id(&self, id: acp::ModelId) {
        self.inner
            .user_selected_model
            .store(true, Ordering::Relaxed);
        self.set_current_model_id_internal(id);
    }

    fn set_current_model_id_internal(&self, id: acp::ModelId) {
        let changed = {
            let mut cur = self.inner.current_model_id.write();
            let changed = *cur != id;
            *cur = id;
            changed
        };
        if changed {
            self.inner
                .model_switch_watch
                .send_modify(|generation| *generation += 1);
        }
    }

    /// Per-model Layer-3 LazinessDetector config for `model_id` (disabled default when absent).
    pub(crate) fn laziness_detector_for(
        &self,
        model_id: &str,
    ) -> config::LazinessDetectorPerModelConfig {
        self.inner
            .catalog
            .read()
            .models
            .get(model_id)
            .map(|e| e.info().laziness_detector.clone())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn insert_test_entry(&self, id: impl Into<String>, entry: ModelEntry) {
        self.inner.catalog.write().models.insert(id.into(), entry);
    }

    #[cfg(test)]
    pub(crate) fn settle_first_catalog_for_tests(&self, ready: bool) {
        self.inner.catalog_progress.send_replace(if ready {
            CatalogProgress::Ready
        } else {
            CatalogProgress::Failed
        });
    }

    pub(crate) fn current_reasoning_effort(&self) -> Option<ReasoningEffort> {
        *self.inner.current_reasoning_effort.read()
    }

    pub(crate) fn set_current_reasoning_effort(&self, effort: Option<ReasoningEffort>) {
        *self.inner.current_reasoning_effort.write() = effort;
    }

    /// Run `f` on the [`ModelEntry`] for `model_id` (catalog key or wire name); `None` if absent.
    fn with_catalog_entry<T>(&self, model_id: &str, f: impl FnOnce(&ModelEntry) -> T) -> Option<T> {
        let cat = self.inner.catalog.read();
        let models = &cat.models;
        let key = resolve_catalog_key(models, &acp::ModelId::new(model_id))?;
        models.get(key.0.as_ref()).map(f)
    }

    /// Whether `model_id` is served by the same endpoint, backend, and session auth as a config already built for another model.
    /// Only then can a request swap in `model_id` without rebuilding the client.
    pub(crate) fn model_shares_route(
        &self,
        model_id: &str,
        base_url: &str,
        api_backend: &xai_grok_sampling_types::ApiBackend,
    ) -> bool {
        let base_url = base_url.trim_end_matches('/');
        self.with_catalog_entry(model_id, |e| {
            !e.has_own_credentials()
                && e.info().api_backend == *api_backend
                && (e.info().base_url.trim_end_matches('/') == base_url
                    || e.api_base_url
                        .as_deref()
                        .is_some_and(|u| u.trim_end_matches('/') == base_url))
        })
        .unwrap_or(false)
    }

    /// mlx-node fork: whether `url` reads the effort of a Messages request for `model` from `extra_body.reasoning_effort`.
    /// Only when `url` itself, query included, served the list (after redirects) that names `model` as an mlx-node
    /// engine row with levels; any other endpoint answers 400 to the field.
    pub(crate) fn reads_extra_body_effort(&self, model: &str, url: &str) -> bool {
        let url = config::route_key(url);
        self.inner.catalog.read().models.values().any(|e| {
            e.info.extra_body_reasoning_effort
                && e.info.has_model_id(model)
                && e.info
                    .discovery_base_url
                    .as_deref()
                    .is_some_and(|listed_at| config::route_key(listed_at) == url)
        })
    }

    /// [`Self::reads_extra_body_effort`] against this catalog as it is when each request is built.
    pub(crate) fn extra_body_effort_gate(&self) -> xai_grok_sampler::SharedExtraBodyEffortGate {
        Arc::new(CatalogExtraBodyEffortGate(self.clone()))
    }

    pub(crate) fn model_supports_reasoning_effort(&self, model_id: &str) -> bool {
        self.with_catalog_entry(model_id, |e| e.info().supports_reasoning_effort)
            .unwrap_or(false)
    }

    /// Looks `model_id` up in the catalog, then returns the id that model sends at this effort.
    pub(crate) fn model_for_effort(
        &self,
        model_id: &str,
        effort: ReasoningEffort,
    ) -> Option<String> {
        self.with_catalog_entry(model_id, |e| e.info().model_at(effort).to_string())
    }

    pub(crate) fn model_default_reasoning_effort(&self, model_id: &str) -> Option<ReasoningEffort> {
        self.with_catalog_entry(model_id, |e| e.info().reasoning_effort)
            .flatten()
    }

    /// The raw catalog `reasoning_efforts` list for `model_id` with no fallback.
    pub(crate) fn model_reasoning_efforts(&self, model_id: &str) -> Vec<ReasoningEffortOption> {
        self.with_catalog_entry(model_id, |e| e.info().reasoning_efforts.clone())
            .unwrap_or_default()
    }

    pub(crate) fn model_supports_reasoning_effort_value(
        &self,
        model_id: &str,
        effort: ReasoningEffort,
    ) -> bool {
        let options = self.model_reasoning_efforts(model_id);
        if options.is_empty() {
            return self.model_supports_reasoning_effort(model_id)
                && matches!(
                    effort,
                    ReasoningEffort::Low
                        | ReasoningEffort::Medium
                        | ReasoningEffort::High
                        | ReasoningEffort::Xhigh
                );
        }
        options.iter().any(|option| option.value == effort)
    }

    pub(crate) fn model_supports_context_window(
        &self,
        model_id: &str,
        window: std::num::NonZeroU64,
    ) -> bool {
        self.with_catalog_entry(model_id, |e| e.info().supports_context_window(window))
            .unwrap_or(false)
    }

    pub(crate) fn model_supports_backend_search(&self, model_id: &str) -> bool {
        self.inner
            .catalog
            .read()
            .models
            .get(model_id)
            .map(|e| e.info().supports_backend_search)
            .unwrap_or(false)
    }

    pub(crate) fn model_compactions_remaining(
        &self,
        model_id: &str,
    ) -> Option<xai_grok_sampling_types::CompactionsRemaining> {
        self.inner
            .catalog
            .read()
            .models
            .get(model_id)
            .and_then(|e| e.info().compactions_remaining)
    }

    pub(crate) fn model_compaction_at_tokens(
        &self,
        model_id: &str,
    ) -> Option<xai_grok_sampling_types::CompactionAtTokens> {
        self.inner
            .catalog
            .read()
            .models
            .get(model_id)
            .and_then(|e| e.info().compaction_at_tokens)
    }

    /// Catalog opt-in to display the served-checkpoint fingerprint for this model.
    pub(crate) fn model_show_model_fingerprint(&self, model_id: &str) -> bool {
        self.with_catalog_entry(model_id, |e| e.info().show_model_fingerprint)
            .unwrap_or(false)
    }

    /// Whether every catalog row whose image flag speaks for `model` (a wire name) at `url`, the URL the request goes
    /// to with every override applied, says it takes no images. No such row, or a silent one, keeps images flowing.
    /// A flag speaks only for its [`config::ModelInfo::supports_images_route`], so a row's `api_base_url`, or a query
    /// its settings add or change, reads unknown unless that URL is the one the list spoke for.
    pub(crate) fn route_takes_no_images(&self, model: &str, url: &str) -> bool {
        let url = config::route_key(url);
        let cat = self.inner.catalog.read();
        let mut rows = cat
            .models
            .values()
            .filter(|e| {
                e.info().has_model_id(model)
                    && e.info()
                        .supports_images_route
                        .as_deref()
                        .is_some_and(|listed_for| config::route_key(listed_for) == url)
            })
            .peekable();
        rows.peek().is_some() && rows.all(|e| e.info().supports_images == Some(false))
    }

    /// [`Self::route_takes_no_images`] against this catalog as it is when each request leaves.
    pub(crate) fn image_gate(&self) -> xai_grok_sampler::SharedImageGate {
        Arc::new(CatalogImageGate(self.clone()))
    }

    pub(crate) fn prompt_suggest_model_pin(&self) -> crate::config::PromptSuggestModelPin {
        self.inner.cfg.read().prompt_suggest_model_pin.clone()
    }

    /// The catalog key `model_id` resolves to, as a config key or a routing slug.
    pub(crate) fn catalog_key(&self, model_id: &str) -> Option<acp::ModelId> {
        resolve_catalog_key(
            &self.inner.catalog.read().models,
            &acp::ModelId::new(model_id),
        )
    }

    /// Whether `model_id` resolves in the current catalog, as a config key or a routing slug.
    pub(crate) fn model_in_catalog(&self, model_id: &str) -> bool {
        self.catalog_key(model_id).is_some()
    }

    #[cfg(test)]
    fn prefetched(&self) -> Option<IndexMap<String, ModelEntry>> {
        self.inner.catalog.read().prefetched.clone()
    }

    #[cfg(test)]
    fn has_fetched_real_catalog(&self) -> bool {
        self.inner.catalog.read().has_fetched_real_catalog
    }

    /// Wait, bounded by one auth refresh plus one fetch, for the first fetch outcome; never triggers a fetch.
    pub(crate) async fn wait_for_first_catalog(&self, remote_fetch_enabled: bool) -> bool {
        const BUDGET: std::time::Duration = crate::http::STARTUP_AUTH_REFRESH_TIMEOUT
            .saturating_add(crate::http::STARTUP_FETCH_TIMEOUT);
        let mut progress = self.inner.catalog_progress.subscribe();
        match *progress.borrow() {
            CatalogProgress::Ready => return true,
            CatalogProgress::Failed => return false,
            CatalogProgress::Pending => {}
        }
        if !remote_fetch_enabled {
            return false;
        }
        // Signed out with a session-only endpoint: no fetch is coming.
        if *self.inner.fetch_auth.read() == ModelFetchAuth::Session
            && self.inner.auth_manager.current_or_expired().is_none()
        {
            return false;
        }
        // Attempts latch `Failed` on exit, so pending plus idle means none started.
        if self.inner.fetches_in_flight.load(Ordering::Acquire) == 0 {
            return *progress.borrow() == CatalogProgress::Ready;
        }
        matches!(
            tokio::time::timeout(BUDGET, progress.wait_for(|p| *p != CatalogProgress::Pending))
                .await,
            Ok(Ok(p)) if *p == CatalogProgress::Ready
        )
    }

    pub(crate) async fn refresh_if_new_etag(&self, etag: String) {
        let matched = {
            let cat = self.inner.catalog.read();
            (cat.etag.as_deref() == Some(etag.as_str())).then(|| cat.stamp.clone())
        };
        let Some(stamp) = matched else {
            tracing::info!(etag = %etag, "models etag changed, refreshing");
            self.spawn_fetch();
            return;
        };
        #[cfg(test)]
        if let Some(hook) = self.inner.etag_matched.lock().take() {
            hook();
        }
        self.renew_cached_rows(&etag, stamp).await;
    }

    /// The endpoint still serves the rows that were in use with `etag` and `stamp`: renew their cache entry, or write
    /// them again when the cache does not hold them (their write failed, or another process wrote after them). Rows of
    /// another scope, of no known fetch, or no longer in use leave the cache alone.
    async fn renew_cached_rows(&self, etag: &str, stamp: Option<CatalogStamp>) {
        let Some(stamp) = stamp.filter(|stamp| stamp.scope == self.cache_scope()) else {
            return;
        };
        if self
            .inner
            .cache
            .renew_ttl(&stamp.scope, stamp.fetched)
            .await
        {
            return;
        }
        let rows = {
            let cat = self.inner.catalog.read();
            if cat.etag.as_deref() != Some(etag) || cat.stamp.as_ref() != Some(&stamp) {
                return;
            }
            cat.prefetched.clone()
        };
        let Some(rows) = rows.filter(|_| stamp.scope == self.cache_scope()) else {
            return;
        };
        let cache = self.inner.cache.clone();
        let etag = etag.to_owned();
        match tokio::task::spawn_blocking(move || {
            cache.persist_confirmed(&rows, Some(&etag), &stamp.scope, stamp.fetched)
        })
        .await
        {
            Ok(Persisted::Written) => {
                tracing::info!("model catalog in use written to the disk cache again")
            }
            Ok(persisted) => tracing::debug!(
                ?persisted,
                "model catalog in use not written to the disk cache"
            ),
            Err(error) => tracing::warn!(%error, "models cache write did not finish"),
        }
    }

    fn notify_models_updated(&self) {
        let available = self.available();
        let current = self.current_model_id();
        let count = available.len();
        xai_grok_telemetry::unified_log::info(
            "model catalog: notifying clients",
            None,
            Some(serde_json::json!({
                "model_count": count,
                "current_model_id": current.0.as_ref(),
            })),
        );
        if let Some(ref gw) = *self.inner.gateway.read() {
            let model_state =
                acp::SessionModelState::new(current, available.values().cloned().collect());
            if let Ok(params) = serde_json::value::to_raw_value(&model_state) {
                gw.forward_fire_and_forget(acp::ExtNotification::new(
                    "x.ai/models/update",
                    params.into(),
                ));
            }
        }
    }

    /// Hot-reload the catalog from `~/.grok/models_cache.json` after an external write (config-watcher detected).
    /// The file is read before the update lock is taken; the rows apply only if the endpoint and login they were read
    /// for are still current, and only over rows in use that are not newer.
    pub(crate) async fn reload_from_disk_cache(&self) {
        let cache = self.inner.cache.clone();
        let scope = self.cache_scope();
        let read_scope = scope.clone();
        let cached = match tokio::task::spawn_blocking(move || cache.load_fresh(&read_scope)).await
        {
            Ok(cached) => cached,
            Err(error) => {
                tracing::warn!(%error, "models cache reload did not finish");
                return;
            }
        };
        let _update = self.inner.catalog_update.lock().await;
        if self.cache_scope() != scope {
            tracing::debug!(
                "models cache reload dropped: the endpoint or login changed while it read"
            );
            return;
        }
        self.apply_disk_cache(scope, cached);
    }

    fn apply_disk_cache(&self, scope: ModelsCacheScope, cached: Option<CacheResult>) {
        let Some(CacheResult {
            models,
            etag,
            fetched,
        }) = cached
        else {
            tracing::debug!("models cache changed on disk but is not loadable; ignoring");
            return;
        };
        let stamp = CatalogStamp { scope, fetched };
        let in_use = self.inner.catalog.read().stamp.clone();
        // A failed write, or another process's late one, can leave the cache older than the rows in use.
        if in_use.is_some_and(|in_use| {
            in_use.scope == stamp.scope
                && in_use.fetched != fetched
                && !fetched.replaces(&in_use.fetched)
        }) {
            tracing::debug!("models cache on disk is older than the catalog in use; ignoring");
            return;
        }

        let same_content = {
            let cat = self.inner.catalog.read();
            cat.prefetched.as_ref().is_some_and(|current| {
                serde_json::to_string(current).ok() == serde_json::to_string(&models).ok()
            })
        };
        if same_content {
            if etag.is_some() {
                let mut cat = self.inner.catalog.write();
                cat.etag = etag;
                cat.stamp = Some(stamp);
            }
            tracing::debug!("models cache changed on disk but catalog is identical; skipping");
            return;
        }

        let cfg = self.inner.cfg.read().clone();
        let count = models.len();
        self.apply_catalog(&cfg, models, etag, Some(stamp));
        tracing::info!(count, "model catalog hot-reloaded from disk cache");
        xai_grok_telemetry::unified_log::info(
            "model catalog: reloaded from external disk-cache write",
            None,
            Some(serde_json::json!({ "model_count": count })),
        );
        self.notify_models_updated();
    }

    fn spawn_catalog_retry(&self, remote_fetch_enabled: bool) {
        self.spawn_catalog_retry_with_backoff(
            remote_fetch_enabled,
            crate::tools::retry::BackoffConfig::new(5, 5_000, 60_000),
        );
    }

    /// [`Self::spawn_catalog_retry`] with an injectable backoff (fast in tests).
    fn spawn_catalog_retry_with_backoff(
        &self,
        remote_fetch_enabled: bool,
        backoff: crate::tools::retry::BackoffConfig,
    ) {
        if !remote_fetch_enabled {
            return;
        }
        if self
            .inner
            .retry_in_flight
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            tracing::debug!("model catalog retry already in flight, skipping");
            return;
        }

        // The whole retry sequence is one attempt to waiters.
        let attempt = FetchAttemptGuard::begin(&self.inner);
        let mgr = self.clone();
        tokio::task::spawn(async move {
            let _attempt = attempt;
            let _retry_guard = RetryInFlightGuard(mgr.inner.clone());
            let result = crate::tools::retry::execute_with_backoff(
                &backoff,
                || {
                    let mgr = mgr.clone();
                    async move {
                        if !mgr.needs_fetch() {
                            return Ok(());
                        }

                        mgr.fetch_and_apply().await;

                        if !mgr.needs_fetch() {
                            Ok(())
                        } else {
                            Err("model catalog fetch returned no models")
                        }
                    }
                },
                |attempt, max_retries, delay| async move {
                    xai_grok_telemetry::unified_log::warn(
                        "model catalog: retry scheduled",
                        None,
                        Some(serde_json::json!({
                            "attempt": attempt,
                            "max_retries": max_retries,
                            "delay_ms": delay.as_millis() as u64,
                        })),
                    );
                },
            )
            .await;

            match result {
                Ok(()) => {
                    let count = mgr.available().len();
                    xai_grok_telemetry::unified_log::info(
                        "model catalog: retry succeeded",
                        None,
                        Some(serde_json::json!({ "model_count": count })),
                    );
                    mgr.notify_models_updated();
                }
                Err(e) => {
                    xai_grok_telemetry::unified_log::warn(
                        "model catalog: all retries exhausted",
                        None,
                        Some(serde_json::json!({ "error": e })),
                    );
                }
            }
        });
    }

    /// Whether the catalog still waits for a fetch: none has given one yet, or its rows' route capabilities are pending.
    fn needs_fetch(&self) -> bool {
        let cat = self.inner.catalog.read();
        !cat.has_fetched_real_catalog || cat.route_capabilities_pending
    }

    /// One-shot background catalog refresh after readiness; no-op when a fresh disk cache already loaded a real catalog.
    pub fn spawn_background_refresh(&self) {
        self.spawn_background_refresh_inner(self.is_models_fetch_enabled());
    }

    fn spawn_background_refresh_inner(&self, remote_fetch_enabled: bool) {
        if !self.needs_fetch() {
            tracing::debug!(
                "skipping startup background model refresh: fresh cache already loaded"
            );
            return;
        }
        self.spawn_catalog_retry(remote_fetch_enabled);
    }

    /// Build a `SamplingConfig` from the current model and auth state.
    pub fn sampling_config(&self) -> SamplingConfig {
        let config = self.inner.cfg.read().clone();
        let auth_manager = self.inner.auth_manager.as_ref();
        let current_model_id = self.current_model_id();
        let all_models = self.models();
        let fallback;
        let current_model = match all_models
            .get(current_model_id.0.as_ref())
            .or_else(|| all_models.values().next())
        {
            Some(m) => m,
            None => {
                let default_id = crate::models::default_model().to_owned();
                tracing::warn!(model = %default_id, "no models available in catalog; using the fallback model id");
                fallback = ModelEntry::fallback(&default_id, &config.endpoints);
                &fallback
            }
        };

        let session_auth = auth_manager.current_or_expired();
        let credentials =
            resolve_credentials(current_model, session_auth.as_ref().map(|a| a.key.as_str()));

        SamplingConfig {
            extra_body_effort_gate: Some(self.extra_body_effort_gate()),
            ..sampling_config_for_model(
                current_model,
                credentials,
                config.endpoints.alpha_test_key.clone(),
                config.client_version.clone(),
                super::resolve_deployment_id(config.endpoints.deployment_key.as_deref()),
                None,
            )
        }
    }

    /// The disk-cache scope for this manager's live endpoints, fetch auth, and
    /// credential, matching the scope the prefetch wrote under.
    fn cache_scope(&self) -> ModelsCacheScope {
        let endpoints = self.inner.cfg.read().endpoints.clone();
        let fetch_auth = *self.inner.fetch_auth.read();
        resolve_models_cache_scope(
            &endpoints,
            fetch_auth,
            self.inner.auth_manager.current_or_expired().as_ref(),
        )
    }

    /// A hung IdP on a cold cache degrades to a session-less fetch instead of stalling boot; the catalog stays and the next refresh retries.
    async fn bounded_startup_auth(auth_manager: &Arc<AuthManager>) -> Option<GrokAuth> {
        Self::bounded_auth_refresh(async { auth_manager.auth().await.ok() }).await
    }

    /// Bounds an auth-refresh future to `STARTUP_AUTH_REFRESH_TIMEOUT`, yielding `None` on timeout.
    /// Split out so the timeout contract is unit-testable without a live IdP.
    async fn bounded_auth_refresh<F>(fut: F) -> Option<GrokAuth>
    where
        F: std::future::Future<Output = Option<GrokAuth>>,
    {
        match tokio::time::timeout(crate::http::STARTUP_AUTH_REFRESH_TIMEOUT, fut).await {
            Ok(auth) => auth,
            Err(_) => {
                tracing::warn!(
                    timeout_secs = crate::http::STARTUP_AUTH_REFRESH_TIMEOUT.as_secs(),
                    "model catalog: auth refresh timed out; fetching without a fresh session"
                );
                None
            }
        }
    }

    fn spawn_fetch(&self) {
        self.spawn_fetch_inner(self.is_models_fetch_enabled());
    }

    fn spawn_fetch_inner(&self, remote_fetch_enabled: bool) {
        if !remote_fetch_enabled {
            tracing::info!("model catalog refresh skipped: remote_fetch disabled");
            return;
        }
        if self
            .inner
            .refresh_in_flight
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            tracing::debug!("model catalog refresh already in flight, skipping");
            return;
        }
        let attempt = FetchAttemptGuard::begin(&self.inner);
        let endpoints = self.inner.cfg.read().endpoints.clone();
        let fetch_auth = *self.inner.fetch_auth.read();
        let auth_manager = self.inner.auth_manager.clone();
        let endpoint = self.inner.endpoint.clone();
        let mgr = self.clone();

        tokio::task::spawn(async move {
            let _attempt = attempt;
            let _refresh_guard = RefreshInFlightGuard(mgr.inner.clone());
            let auth = Self::bounded_startup_auth(&auth_manager).await;
            let scope = mgr.fetch_scope(&endpoints, fetch_auth);
            let fetched = match tokio::time::timeout(
                crate::http::STARTUP_FETCH_TIMEOUT,
                endpoint.fetch_models(endpoints, auth, fetch_auth),
            )
            .await
            {
                Ok(fetched) => fetched,
                Err(_) => {
                    tracing::warn!("etag-triggered model refresh timed out");
                    ModelsPrefetch::Unavailable
                }
            };
            if !mgr.commit_fetch(&scope, fetched).await {
                return;
            }
            tracing::info!("models manager refreshed");
            mgr.notify_models_updated();
        });
    }

    async fn fetch_and_apply(&self) {
        self.fetch_and_apply_inner(self.is_models_fetch_enabled())
            .await
    }

    async fn fetch_and_apply_inner(&self, remote_fetch_enabled: bool) {
        if !remote_fetch_enabled {
            tracing::info!("model catalog refresh skipped: remote_fetch disabled");
            return;
        }
        let _attempt = FetchAttemptGuard::begin(&self.inner);
        let auth = Self::bounded_startup_auth(&self.inner.auth_manager).await;
        let has_auth = auth.is_some();
        let fetch_auth = *self.inner.fetch_auth.read();
        let endpoints = self.inner.cfg.read().endpoints.clone();
        let scope = self.fetch_scope(&endpoints, fetch_auth);
        xai_grok_telemetry::unified_log::info(
            "model catalog: fetching",
            None,
            Some(serde_json::json!({
                "has_auth": has_auth,
                "fetch_auth": format!("{fetch_auth:?}"),
            })),
        );
        let endpoint = self.inner.endpoint.clone();
        let fetched = match tokio::time::timeout(
            crate::http::STARTUP_FETCH_TIMEOUT,
            endpoint.fetch_models(endpoints, auth, fetch_auth),
        )
        .await
        {
            Ok(fetched) => fetched,
            Err(_elapsed) => {
                tracing::warn!(
                    timeout_secs = crate::http::STARTUP_FETCH_TIMEOUT.as_secs(),
                    "model catalog fetch timed out"
                );
                ModelsPrefetch::Unavailable
            }
        };
        let success = self.commit_fetch(&scope, fetched).await;
        if success {
            xai_grok_telemetry::unified_log::info(
                "model catalog: fetch succeeded",
                None,
                Some(serde_json::json!({
                    "model_count": self.available().len(),
                })),
            );
        }
    }

    /// The scope a fetch of `endpoints` with `fetch_auth` writes under.
    fn fetch_scope(
        &self,
        endpoints: &config::EndpointsConfig,
        fetch_auth: ModelFetchAuth,
    ) -> ModelsCacheScope {
        resolve_models_cache_scope(
            endpoints,
            fetch_auth,
            self.inner.auth_manager.current_or_expired().as_ref(),
        )
    }

    /// Publishes rows fetched under `scope` with the ETag their response carried, against the config current now, then
    /// writes them to the disk cache. Rows are dropped before either when a reload left their endpoint or login, or the
    /// rows in use for `scope` come from a fetch sent after theirs; a dropped fetch leaves the catalog needing the next
    /// one. The write runs after the update lock is released, so a slow disk holds up only other cache writes; what it
    /// did counts only while these rows are still in use. Rows whose write failed keep serving while the cache keeps its
    /// older entry, which [`Self::renew_cached_rows`] does not renew and a disk reload does not apply; rows the disk
    /// refuses for a newer entry give way to that entry.
    async fn commit_fetch(
        &self,
        scope: &ModelsCacheScope,
        fetched: ModelsPrefetch<ModelEntry>,
    ) -> bool {
        let (rows, write) = match fetched {
            ModelsPrefetch::Unavailable => {
                self.note_failed_fetch();
                return false;
            }
            ModelsPrefetch::Cached(rows) => (rows, None),
            ModelsPrefetch::Fetched(write) => (write.rows(), Some(write)),
        };
        let stamp = CatalogStamp {
            scope: scope.clone(),
            fetched: rows.fetched,
        };
        {
            let _update = self.inner.catalog_update.lock().await;
            if !self.fetch_is_current(scope, rows.fetched) {
                return false;
            }
            let cfg = self.inner.cfg.read().clone();
            self.apply_catalog(&cfg, rows.models, rows.etag, Some(stamp.clone()));
        }
        let Some(write) = write else {
            return true;
        };
        let persisted = tokio::task::spawn_blocking(move || write.store())
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "models cache write did not finish");
                Persisted::IoFailed
            });
        if self.inner.catalog.read().stamp.as_ref() != Some(&stamp) {
            return true;
        }
        match persisted {
            Persisted::Written => {}
            Persisted::IoFailed => {
                tracing::warn!(
                    "model catalog fetch kept in memory only: its disk cache write failed"
                )
            }
            Persisted::NewerOnDisk => {
                tracing::info!("model catalog fetch gives way to the newer one in the disk cache");
                self.reload_from_disk_cache().await;
            }
        }
        true
    }

    /// Whether rows fetched under `scope` by the fetch stamped `fetched` may replace the rows in use: `scope` is still
    /// current, and the rows in use were fetched for another scope, or for `scope` before them.
    fn fetch_is_current(&self, scope: &ModelsCacheScope, fetched: FetchStamp) -> bool {
        let in_use = self.inner.catalog.read().stamp.clone();
        let current = self.cache_scope() == *scope
            && in_use
                .is_none_or(|in_use| in_use.scope != *scope || fetched.replaces(&in_use.fetched));
        if !current {
            tracing::info!(
                "model catalog fetch dropped: the endpoint or login changed while it ran, or the catalog in use came from a later fetch"
            );
        }
        current
    }

    /// Publish a resolved catalog under one atomic write, then reselect the model (default on first real catalog, else keep current if present).
    fn apply_catalog(
        &self,
        cfg: &config::Config,
        models: IndexMap<String, ModelEntry>,
        new_etag: Option<String>,
        stamp: Option<CatalogStamp>,
    ) {
        let (first_real_catalog, excludes_all) = {
            let mut cat = self.inner.catalog.write();
            let first_real_catalog = !cat.has_fetched_real_catalog;
            cat.has_fetched_real_catalog = true;
            cat.route_capabilities_pending = false;
            cat.prefetched = Some(models);
            cat.models = resolve_model_catalog(cfg, cat.prefetched.clone());
            cat.etag = new_etag;
            cat.allowlist_excludes_all = allowlist_matches_nothing(cfg, &cat.models);
            cat.stamp = stamp;
            self.inner
                .catalog_progress
                .send_replace(CatalogProgress::Ready);
            (first_real_catalog, cat.allowlist_excludes_all)
        };
        if excludes_all {
            tracing::error!("allowed_models excludes all fetched models; prompts will be blocked");
        }

        // Respect an explicit pre-catalog `/model` pick: auto-select the default on the first catalog only when the user hasn't chosen
        // Either way a now-invalid selection is replaced.
        if first_real_catalog && !self.inner.user_selected_model.load(Ordering::Relaxed) {
            self.reselect_default_model(cfg);
        } else {
            self.reselect_current_model_if_missing(cfg);
        }
    }

    /// Applies a fetched catalog; `None` (a failed fetch) keeps the current models and returns false.
    #[cfg(test)]
    fn apply_refresh_result(
        &self,
        config: &config::Config,
        new_prefetched: Option<IndexMap<String, ModelEntry>>,
        new_etag: Option<String>,
    ) -> bool {
        let Some(new_prefetched) = new_prefetched else {
            self.note_failed_fetch();
            return false;
        };
        self.apply_catalog(config, new_prefetched, new_etag, None);
        true
    }

    /// A fetch gave no rows: the current models stay.
    fn note_failed_fetch(&self) {
        tracing::warn!("model refresh failed, leaving existing models unchanged");
        self.inner.catalog_progress.send_if_modified(|p| {
            let first_failure = *p == CatalogProgress::Pending;
            if first_failure {
                *p = CatalogProgress::Failed;
            }
            first_failure
        });
        xai_grok_telemetry::unified_log::warn(
            "model catalog refresh failed",
            None,
            Some(serde_json::json!({
                "had_real_catalog": self.inner.catalog.read().has_fetched_real_catalog,
            })),
        );
    }

    pub fn allowlist_excludes_all(&self) -> bool {
        self.inner.catalog.read().allowlist_excludes_all
    }

    /// The message that stops a prompt because `allowed_models` excludes every model, or `None`.
    pub(crate) fn prompt_block_message(&self) -> Option<String> {
        self.allowlist_excludes_all()
            .then(|| allowlist_excludes_all_message(&self.inner.cfg.read()))
    }

    /// Re-pick the default when the current model is gone or unselectable; auth visibility never evicts an explicit user pick.
    fn reselect_current_model_if_missing(&self, config: &config::Config) {
        let current = self.inner.current_model_id.read().clone();
        let user_selected = self.inner.user_selected_model.load(Ordering::Relaxed);
        let needs_reselection = {
            let cat = self.inner.catalog.read();
            let models = &cat.models;
            match models.get(current.0.as_ref()) {
                None => true,
                Some(entry) => {
                    !entry.info.user_selectable
                        || (!user_selected && !entry.info.visible_for_auth(self.is_session_auth()))
                }
            }
        };
        if !needs_reselection {
            return;
        }
        let (key, _, source) = {
            let cat = self.inner.catalog.read();
            let models = &cat.models;
            resolve_default_model(config, models, self.is_session_auth())
        };
        let new_id = acp::ModelId::new(Arc::from(key));
        tracing::info!(
            old = %current.0, new = %new_id.0, source = %source,
            "current model not in new catalog, reselecting default"
        );
        self.set_current_model_id_internal(new_id);
    }

    fn reselect_default_model(&self, config: &config::Config) {
        let (key, _, source) = {
            let cat = self.inner.catalog.read();
            let models = &cat.models;
            resolve_default_model(config, models, self.is_session_auth())
        };
        let new_id = acp::ModelId::new(Arc::from(key));
        let current = self.inner.current_model_id.read().clone();
        if current.0.as_ref() != new_id.0.as_ref() {
            tracing::info!(
                old = %current.0, new = %new_id.0, source = %source,
                "re-resolved default model after catalog populated"
            );
            self.set_current_model_id_internal(new_id);
        }
    }
}

struct CatalogExtraBodyEffortGate(ModelsManager);

impl std::fmt::Debug for CatalogExtraBodyEffortGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CatalogExtraBodyEffortGate")
    }
}

impl xai_grok_sampler::ExtraBodyEffortGate for CatalogExtraBodyEffortGate {
    fn reads_extra_body_effort(&self, model: &str, url: &str) -> bool {
        self.0.reads_extra_body_effort(model, url)
    }
}

struct CatalogImageGate(ModelsManager);

impl std::fmt::Debug for CatalogImageGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CatalogImageGate")
    }
}

impl xai_grok_sampler::ImageGate for CatalogImageGate {
    fn takes_no_images(&self, model: &str, url: &str) -> bool {
        self.0.route_takes_no_images(model, url)
    }
}

#[cfg(test)]
mod tests;
