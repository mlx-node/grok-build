use super::super::{
    CACHE_TTL, CacheAuthMethod, Commit, MODELS_CACHE_FILE, ModelsCache, ModelsCacheManager,
    ModelsCacheScope, ModelsFetchFuture, allowlist_denied_message, build_prefetched_map,
    evaluate_models_commit, resolve_live_models_cache_scope, resolve_models_cache_scope,
    resolve_prefetch_inputs_from_parts, resolve_startup_endpoints,
    selectable_catalog_key_for_persisted,
};
use super::*;
use chrono::{Duration as ChronoDuration, Utc};
use std::collections::BTreeSet;
fn test_manager() -> ModelsManager {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
    let tmp = tempfile::TempDir::new().unwrap();
    let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
    ModelsManagerBuilder::new(
        None,
        IndexMap::new(),
        acp::ModelId::new("default"),
        auth_manager,
        config::Config::default(),
    )
    .cache(test_cache_manager(tmp.path()))
    .build()
}
/// Cold manager (no prefetch, isolated cache and auth) over `endpoint`.
fn cold_manager(cfg: config::Config, endpoint: Arc<dyn ModelsEndpoint>) -> ModelsManager {
    let tmp = tempfile::TempDir::new().unwrap();
    let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
    ModelsManagerBuilder::new(
        None,
        IndexMap::new(),
        acp::ModelId::new("default"),
        auth_manager,
        cfg,
    )
    .endpoint(endpoint)
    .cache(test_cache_manager(tmp.path()))
    .build()
}
struct HangingEndpoint;
impl ModelsEndpoint for HangingEndpoint {
    fn fetch_models(
        &self,
        _endpoints: config::EndpointsConfig,
        _auth: Option<GrokAuth>,
        _fetch_auth: ModelFetchAuth,
    ) -> ModelsFetchFuture {
        Box::pin(std::future::pending())
    }
}
struct FailingEndpoint;
impl ModelsEndpoint for FailingEndpoint {
    fn fetch_models(
        &self,
        _endpoints: config::EndpointsConfig,
        _auth: Option<GrokAuth>,
        _fetch_auth: ModelFetchAuth,
    ) -> ModelsFetchFuture {
        Box::pin(async { ModelsPrefetch::Unavailable })
    }
}
struct CountingEndpoint {
    calls: Arc<std::sync::atomic::AtomicUsize>,
}
impl ModelsEndpoint for CountingEndpoint {
    fn fetch_models(
        &self,
        _endpoints: config::EndpointsConfig,
        _auth: Option<GrokAuth>,
        _fetch_auth: ModelFetchAuth,
    ) -> ModelsFetchFuture {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { ModelsPrefetch::Unavailable })
    }
}
struct SlowEndpoint {
    catalog: IndexMap<String, ModelEntry>,
    delay: std::time::Duration,
}
impl ModelsEndpoint for SlowEndpoint {
    fn fetch_models(
        &self,
        _endpoints: config::EndpointsConfig,
        _auth: Option<GrokAuth>,
        _fetch_auth: ModelFetchAuth,
    ) -> ModelsFetchFuture {
        let catalog = self.catalog.clone();
        let delay = self.delay;
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            cached(catalog)
        })
    }
}
#[tokio::test]
async fn catalog_retry_recovers_after_endpoint_returns() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct RecoveringEndpoint {
        calls: Arc<AtomicUsize>,
        catalog: IndexMap<String, ModelEntry>,
    }
    impl ModelsEndpoint for RecoveringEndpoint {
        fn fetch_models(
            &self,
            _endpoints: config::EndpointsConfig,
            _auth: Option<GrokAuth>,
            _fetch_auth: ModelFetchAuth,
        ) -> ModelsFetchFuture {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            let out = if n == 0 {
                ModelsPrefetch::Unavailable
            } else {
                cached(self.catalog.clone())
            };
            Box::pin(async move { out })
        }
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
    let mgr = ModelsManagerBuilder::new(
        None,
        IndexMap::new(),
        acp::ModelId::new("default"),
        auth_manager,
        config::Config::default(),
    )
    .endpoint(Arc::new(RecoveringEndpoint {
        calls: calls.clone(),
        catalog: make_prefetched(&["grok-4"]),
    }))
    .build();
    assert!(!mgr.has_fetched_real_catalog());
    mgr.spawn_catalog_retry_with_backoff(true, crate::tools::retry::BackoffConfig::new(5, 1, 10));
    let mut recovered = false;
    for _ in 0..200 {
        if mgr.has_fetched_real_catalog() {
            recovered = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        recovered,
        "catalog retry did not recover after the endpoint returned"
    );
    assert!(mgr.models().contains_key("grok-4"));
    assert!(
        calls.load(Ordering::SeqCst) >= 2,
        "expected a failed attempt then a success",
    );
}
#[tokio::test]
#[serial]
async fn disk_cache_reload_applies_without_fetching() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let tmp = tempfile::TempDir::new().unwrap();
    let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
    let mgr = ModelsManagerBuilder::new(
        None,
        IndexMap::new(),
        acp::ModelId::new("default"),
        auth_manager,
        config_from_toml("[models]\ndefault = \"grok-4.5\""),
    )
    .endpoint(Arc::new(CountingEndpoint {
        calls: calls.clone(),
    }))
    .cache(test_cache_manager(tmp.path()))
    .build();
    let seeder = test_cache_manager(tmp.path());
    seeder.persist(
        &make_prefetched(&["grok-4.5"]),
        Some("etag-x"),
        &mgr.cache_scope(),
        FetchStamp::sent_at(Utc::now()),
    );
    mgr.reload_from_disk_cache().await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the disk cache load must never hit the transport",
    );
    assert!(mgr.models().contains_key("grok-4.5"));
    assert!(mgr.has_fetched_real_catalog());
    assert_eq!(
        mgr.current_model_id().0.as_ref(),
        "grok-4.5",
        "first real catalog from the disk cache must resolve the configured default",
    );
}
#[tokio::test(start_paused = true)]
async fn hanging_fetch_does_not_block_refresh() {
    let mgr = cold_manager(config::Config::default(), Arc::new(HangingEndpoint));
    tokio::time::timeout(
        crate::http::STARTUP_FETCH_TIMEOUT * 10,
        mgr.fetch_and_apply_inner(true),
    )
    .await
    .expect("fetch_and_apply_inner must return despite a hanging endpoint");
    assert!(
        !mgr.has_fetched_real_catalog(),
        "a timed-out fetch must not mark a real catalog",
    );
}
#[tokio::test(start_paused = true)]
async fn slow_fetch_within_timeout_still_applies() {
    let mgr = cold_manager(
        config::Config::default(),
        Arc::new(SlowEndpoint {
            catalog: make_prefetched(&["grok-4"]),
            delay: crate::http::STARTUP_FETCH_TIMEOUT / 2,
        }),
    );
    mgr.fetch_and_apply_inner(true).await;
    assert!(
        mgr.has_fetched_real_catalog(),
        "a fetch within the timeout must apply, not degrade",
    );
    assert!(mgr.models().contains_key("grok-4"));
}
#[tokio::test(start_paused = true)]
async fn etag_refresh_is_bounded_and_single_flighted() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct CountingHangEndpoint {
        calls: Arc<AtomicUsize>,
    }
    impl ModelsEndpoint for CountingHangEndpoint {
        fn fetch_models(
            &self,
            _endpoints: config::EndpointsConfig,
            _auth: Option<GrokAuth>,
            _fetch_auth: ModelFetchAuth,
        ) -> ModelsFetchFuture {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(std::future::pending())
        }
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
    let mgr = ModelsManagerBuilder::new(
        None,
        IndexMap::new(),
        acp::ModelId::new("default"),
        auth_manager,
        config::Config::default(),
    )
    .endpoint(Arc::new(CountingHangEndpoint {
        calls: calls.clone(),
    }))
    .build();
    mgr.spawn_fetch_inner(true);
    tokio::task::yield_now().await;
    mgr.spawn_fetch_inner(true);
    tokio::task::yield_now().await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "single-flight: only one etag fetch in flight at a time",
    );
    tokio::time::sleep(crate::http::STARTUP_FETCH_TIMEOUT * 2).await;
    tokio::task::yield_now().await;
    mgr.spawn_fetch_inner(true);
    tokio::task::yield_now().await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "after the timeout cleared the in-flight guard, a new etag fetch proceeds",
    );
    mgr.spawn_fetch_inner(false);
    tokio::task::yield_now().await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "disabled gate must not fetch"
    );
}
#[tokio::test(start_paused = true)]
async fn first_catalog_wait_unblocks_on_fetch_and_skips_dead_dwell() {
    let mgr = cold_manager(
        config_from_toml("[endpoints]\ndeployment_key = \"deploy-key\""),
        Arc::new(SlowEndpoint {
            catalog: make_prefetched(&["grok-4"]),
            delay: crate::http::STARTUP_FETCH_TIMEOUT / 2,
        }),
    );
    let start = tokio::time::Instant::now();
    assert!(
        !mgr.wait_for_first_catalog(/*remote_fetch_enabled*/ false)
            .await
    );
    assert_eq!(start.elapsed(), std::time::Duration::ZERO);
    let start = tokio::time::Instant::now();
    assert!(
        !mgr.wait_for_first_catalog(/*remote_fetch_enabled*/ true)
            .await
    );
    assert_eq!(start.elapsed(), std::time::Duration::ZERO);
    mgr.spawn_fetch_inner(true);
    assert!(
        mgr.wait_for_first_catalog(/*remote_fetch_enabled*/ true)
            .await,
        "the wait must observe the completed fetch",
    );
    assert!(mgr.models().contains_key("grok-4"));
    let start = tokio::time::Instant::now();
    assert!(
        mgr.wait_for_first_catalog(/*remote_fetch_enabled*/ true)
            .await
    );
    assert_eq!(start.elapsed(), std::time::Duration::ZERO);
}
#[tokio::test(start_paused = true)]
async fn first_catalog_wait_unblocks_on_failed_fetch() {
    let mgr = cold_manager(
        config_from_toml("[endpoints]\ndeployment_key = \"deploy-key\""),
        Arc::new(FailingEndpoint),
    );
    let budget = crate::http::STARTUP_AUTH_REFRESH_TIMEOUT + crate::http::STARTUP_FETCH_TIMEOUT;
    let start = tokio::time::Instant::now();
    mgr.spawn_fetch_inner(true);
    assert!(
        !mgr.wait_for_first_catalog(/*remote_fetch_enabled*/ true)
            .await
    );
    assert!(start.elapsed() < budget, "failure must beat the budget");
}
#[tokio::test(start_paused = true)]
async fn first_catalog_wait_is_bounded() {
    let mgr = cold_manager(
        config_from_toml("[endpoints]\ndeployment_key = \"deploy-key\""),
        Arc::new(HangingEndpoint),
    );
    let budget = crate::http::STARTUP_AUTH_REFRESH_TIMEOUT + crate::http::STARTUP_FETCH_TIMEOUT;
    let _attempt = FetchAttemptGuard::begin(&mgr.inner);
    let start = tokio::time::Instant::now();
    assert!(
        !mgr.wait_for_first_catalog(/*remote_fetch_enabled*/ true)
            .await
    );
    assert_eq!(start.elapsed(), budget, "only the budget ends this wait");
}
#[tokio::test(start_paused = true)]
#[serial]
async fn first_catalog_wait_skips_when_remote_fetch_disabled_for_xai_endpoint() {
    let _no_key = EnvGuard::unset("XAI_API_KEY");
    let _no_legacy_key = EnvGuard::unset("GROK_CODE_XAI_API_KEY");
    let cfg = config_from_toml("[endpoints]\nmodels_base_url = \"https://api.x.ai/v1\"\n");
    let mgr = cold_manager(cfg, Arc::new(HangingEndpoint));
    assert!(!mgr.is_models_fetch_enabled());
    let start = tokio::time::Instant::now();
    mgr.spawn_fetch_inner(false);
    assert!(
        !mgr.wait_for_first_catalog(mgr.is_models_fetch_enabled())
            .await
    );
    assert_eq!(start.elapsed(), std::time::Duration::ZERO);
}
#[tokio::test(start_paused = true)]
async fn first_catalog_wait_observes_inline_fetch() {
    let mgr = cold_manager(
        config_from_toml("[endpoints]\ndeployment_key = \"deploy-key\""),
        Arc::new(SlowEndpoint {
            catalog: make_prefetched(&["grok-4"]),
            delay: crate::http::STARTUP_FETCH_TIMEOUT / 2,
        }),
    );
    let ((), ready) = tokio::join!(
        mgr.fetch_and_apply_inner(/*remote_fetch_enabled*/ true),
        mgr.wait_for_first_catalog(/*remote_fetch_enabled*/ true),
    );
    assert!(ready, "the wait must observe the inline fetch's outcome");
}
#[tokio::test(start_paused = true)]
async fn new_fetch_attempt_supersedes_failed_latch() {
    let mgr = cold_manager(
        config_from_toml("[endpoints]\ndeployment_key = \"deploy-key\""),
        Arc::new(FailingEndpoint),
    );
    mgr.fetch_and_apply_inner(true).await;
    assert_eq!(
        *mgr.inner.catalog_progress.borrow(),
        CatalogProgress::Failed
    );
    let attempt = FetchAttemptGuard::begin(&mgr.inner);
    assert_eq!(
        *mgr.inner.catalog_progress.borrow(),
        CatalogProgress::Pending,
        "a new attempt must supersede the stale failure",
    );
    drop(attempt);
    assert_eq!(
        *mgr.inner.catalog_progress.borrow(),
        CatalogProgress::Failed,
        "the last attempt out without an outcome must latch",
    );
    let start = tokio::time::Instant::now();
    assert!(
        !mgr.wait_for_first_catalog(/*remote_fetch_enabled*/ true)
            .await
    );
    assert_eq!(start.elapsed(), std::time::Duration::ZERO);
}
fn config_from_toml(toml: &str) -> config::Config {
    config::Config::new_from_toml_cfg(&toml::from_str(toml).unwrap()).unwrap()
}
#[test]
fn model_show_model_fingerprint_reads_catalog_flag() {
    let mgr = test_manager();
    let mut flagged = make_model_entry("fp-model");
    flagged.info.show_model_fingerprint = true;
    mgr.insert_test_entry("fp-model", flagged);
    mgr.insert_test_entry("plain-model", make_model_entry("plain-model"));
    let mut custom = make_model_entry("enterprise-slug");
    custom.info.show_model_fingerprint = true;
    mgr.insert_test_entry("enterprise-key", custom);
    assert!(mgr.model_show_model_fingerprint("fp-model"));
    assert!(!mgr.model_show_model_fingerprint("plain-model"));
    assert!(!mgr.model_show_model_fingerprint("missing-model"));
    assert!(
        mgr.model_show_model_fingerprint("enterprise-slug"),
        "slug lookup must resolve to the catalog key and read the flag",
    );
    assert!(mgr.model_show_model_fingerprint("enterprise-key"));
}
#[test]
fn route_takes_no_images_reads_rows_for_the_wire_model_and_base_url() {
    let mgr = test_manager();
    let row = |model: &str, base_url: &str, supports_images: Option<bool>| {
        let mut entry = make_model_entry(model);
        entry.info.base_url = base_url.to_string();
        entry.info.supports_images = supports_images;
        entry.info.supports_images_route = Some(base_url.to_string());
        entry
    };
    mgr.insert_test_entry("text-key", row("text-slug", "http://a/v1", Some(false)));
    mgr.insert_test_entry(
        "vision-model",
        row("vision-model", "http://a/v1", Some(true)),
    );
    mgr.insert_test_entry("silent-model", row("silent-model", "http://a/v1", None));
    mgr.insert_test_entry("shared-a", row("shared", "http://a/v1", Some(false)));
    mgr.insert_test_entry("shared-b", row("shared", "http://b/v1", Some(true)));
    assert!(
        mgr.route_takes_no_images("text-slug", "http://a/v1/"),
        "the wire name on its own base URL reads the row's flag"
    );
    assert!(
        !mgr.route_takes_no_images("text-key", "http://a/v1"),
        "a catalog key is not a wire name"
    );
    assert!(!mgr.route_takes_no_images("vision-model", "http://a/v1"));
    assert!(!mgr.route_takes_no_images("silent-model", "http://a/v1"));
    assert!(!mgr.route_takes_no_images("missing-model", "http://a/v1"));
    assert!(
        !mgr.route_takes_no_images("text-slug", "http://b/v1"),
        "another endpoint is another route"
    );
    assert!(mgr.route_takes_no_images("shared", "http://a/v1"));
    assert!(!mgr.route_takes_no_images("shared", "http://b/v1"));
}
#[test]
#[serial]
fn an_api_base_url_override_keeps_the_text_only_flag_where_requests_still_go_to_base_url() {
    let mgr = test_manager();
    let mut listed = make_model_entry("text-slug");
    listed.info.base_url = "http://listed/v1".to_owned();
    listed.info.supports_images = Some(false);
    listed.info.supports_images_route = Some("http://listed/v1".to_owned());
    listed.env_key = Some(config::EnvKeys::single("R9_TEXT_MODEL_KEY"));
    let entry = config::ConfigModelOverride {
        api_base_url: Some("http://api-key/v1".to_owned()),
        ..Default::default()
    }
    .apply(
        "text-key",
        Some(listed),
        &config::EndpointsConfig::default(),
    );
    mgr.insert_test_entry("text-key", entry.clone());
    let _xai_key = EnvGuard::set("XAI_API_KEY", "env-key");

    let model_key = EnvGuard::set("R9_TEXT_MODEL_KEY", "model-key");
    let to_base_url = resolve_credentials(&entry, None).base_url;
    assert_eq!(
        "http://listed/v1", to_base_url,
        "a per-model key sends to base_url"
    );
    assert!(
        mgr.route_takes_no_images("text-slug", &to_base_url),
        "the listed route keeps its text-only flag"
    );
    drop(model_key);

    let to_api_base_url = resolve_credentials(&entry, None).base_url;
    assert_eq!(
        "http://api-key/v1", to_api_base_url,
        "the API-key fallback sends to api_base_url"
    );
    assert!(
        !mgr.route_takes_no_images("text-slug", &to_api_base_url),
        "no row lists that URL, so it is unknown"
    );
}
/// A `[model.<key>]` override keeps the listed text-only flag on its listed route: the request the row sends reads it
/// when it goes to that route, in either query spelling, and reads unknown anywhere else.
#[test]
fn a_same_route_override_keeps_the_text_only_flag_in_either_query_spelling() {
    let listed = || {
        let mut row = make_model_entry("text-slug");
        row.info.base_url = "http://gw/v1?route=text".to_owned();
        row.info.supports_images = Some(false);
        row.info.supports_images_route = Some("http://gw/v1?route=text".to_owned());
        row.api_key = Some("model-key".to_owned());
        IndexMap::from([("text-key".to_owned(), row)])
    };
    for (spelling, table, keeps) in [
        (
            "query in query_params",
            "base_url = \"http://gw/v1\"\nquery_params = { route = \"text\" }",
            true,
        ),
        (
            "query in base_url",
            "base_url = \"http://gw/v1/?route=text\"",
            true,
        ),
        ("no query", "base_url = \"http://gw/v1\"", false),
        (
            "another query",
            "base_url = \"http://gw/v1\"\nquery_params = { route = \"vision\" }",
            false,
        ),
    ] {
        let cfg = config_from_toml(&format!("[model.\"text-key\"]\n{table}"));
        let row = resolve_model_catalog(&cfg, Some(listed()))["text-key"].clone();
        assert_eq!(
            (
                row.info.supports_images,
                row.info.supports_images_route.as_deref()
            ),
            (Some(false), Some("http://gw/v1?route=text")),
            "{spelling}: the flag stays with the route it was listed for"
        );
        let mgr = test_manager();
        mgr.insert_test_entry("text-key", row.clone());
        let sampling = sampling_config_for_model(
            &row,
            resolve_credentials(&row, None),
            None,
            None,
            None,
            None,
        );
        let sends_to =
            xai_grok_sampler::request_base_url(&sampling.base_url, &sampling.query_params);
        assert_eq!(
            mgr.route_takes_no_images("text-slug", &sends_to),
            keeps,
            "{spelling}: {sends_to}"
        );
    }
}
/// An mlx-node row's `extra_body` effort speaks for the URL whose list it came from, query included, in any spelling.
#[test]
fn the_extra_body_effort_reads_the_listed_url_query_included() {
    let mgr = test_manager();
    let row = |listed_at: &str| {
        let mut entry = make_model_entry("mlx-row");
        entry.info.extra_body_reasoning_effort = true;
        entry.info.discovery_base_url = Some(listed_at.to_owned());
        entry
    };
    mgr.insert_test_entry("mlx-row", row("http://gw/v1?route=text"));
    assert!(mgr.reads_extra_body_effort("mlx-row", "http://gw/v1?route=text"));
    assert!(
        mgr.reads_extra_body_effort("mlx-row", "http://gw/v1/?route=text"),
        "the same URL with a slash before its query"
    );
    assert!(!mgr.reads_extra_body_effort("mlx-row", "http://gw/v1"));
    mgr.insert_test_entry("mlx-row", row("http://gw/v1/"));
    assert!(mgr.reads_extra_body_effort("mlx-row", "http://gw/v1"));
    assert!(
        !mgr.reads_extra_body_effort("mlx-row", "http://gw/v1?route=text"),
        "a list read without the query says nothing of the query's route"
    );
}
#[test]
fn reasoning_effort_helpers_resolve_wire_name_to_catalog_key() {
    let mgr = test_manager();
    let mut custom = make_model_entry("enterprise-slug");
    custom.info.supports_reasoning_effort = true;
    custom.info.reasoning_effort = Some(ReasoningEffort::High);
    custom.info.reasoning_efforts = vec![ReasoningEffortOption {
        id: "high".into(),
        value: ReasoningEffort::High,
        label: "High".into(),
        description: None,
        default: true,
    }];
    mgr.insert_test_entry("enterprise-key", custom);
    for id in ["enterprise-key", "enterprise-slug"] {
        assert!(mgr.model_supports_reasoning_effort(id));
        assert_eq!(
            mgr.model_default_reasoning_effort(id),
            Some(ReasoningEffort::High)
        );
        assert_eq!(mgr.model_reasoning_efforts(id).len(), 1);
    }
    assert!(!mgr.model_supports_reasoning_effort("missing-model"));
    assert_eq!(mgr.model_default_reasoning_effort("missing-model"), None);
    assert!(mgr.model_reasoning_efforts("missing-model").is_empty());
}
#[test]
fn default_model_honors_allowlist_when_no_default_set() {
    let cfg = config_from_toml(
        r#"
            [models]
            allowed_models = ["keep-*"]
            [model.zzz-first]
            model = "zzz-first"
            base_url = "https://api.x.ai/v1"
            context_window = 256000
            [model.keep-one]
            model = "keep-one"
            base_url = "https://api.x.ai/v1"
            context_window = 256000
            "#,
    );
    let catalog = resolve_model_catalog(&cfg, None);
    let (_key, entry, _src) = resolve_default_model(&cfg, &catalog, true);
    assert!(
        entry.info.user_selectable,
        "picked non-selectable {}",
        entry.model
    );
}
#[test]
fn validate_selectable_rejects_bad_allowlists() {
    let excluded = config_from_toml(
        r#"
            [models]
            default = "grok-3"
            allowed_models = ["grok-4*"]
            [model.grok-3]
            model = "grok-3"
            base_url = "https://api.x.ai/v1"
            context_window = 256000
            [model.grok-4]
            model = "grok-4"
            base_url = "https://api.x.ai/v1"
            context_window = 256000
            "#,
    );
    let catalog = resolve_model_catalog(&excluded, None);
    assert!(
        validate_selectable(&excluded, &catalog)
            .unwrap_err()
            .contains("grok-3")
    );
    let zero = config_from_toml(
        r#"
            [models]
            allowed_models = ["nomatch-*"]
            [model.grok-4]
            model = "grok-4"
            base_url = "https://api.x.ai/v1"
            context_window = 256000
            "#,
    );
    let catalog = resolve_model_catalog(&zero, None);
    assert!(validate_selectable(&zero, &catalog).is_err());
}
#[test]
fn from_config_defers_validate_without_prefetch() {
    let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
    let mut cfg = config::Config::default();
    cfg.requirements.allowed_models.pin(
        crate::agent::config::AllowlistPin::List(vec!["nomatch-*".into()]),
        crate::config::RequirementSource::Unknown,
    );
    let mgr = ModelsManager::from_config(&cfg, None, auth_manager)
        .expect("cold start must not validate against built-ins-only");
    assert!(
        !mgr.has_fetched_real_catalog(),
        "no prefetch means the first-fetch gate has not run"
    );
    assert!(
        mgr.allowlist_excludes_all(),
        "from_config must latch the prompt-path guard on a builtins-only miss"
    );
}
#[test]
fn set_session_model_fleet_deny_uses_organization_message() {
    let raw: toml::Value = toml::from_str(
        r#"
            [models]
            [model.grok-3]
            model = "grok-3"
            base_url = "https://api.x.ai/v1"
            context_window = 256000
            [model.grok-4]
            model = "grok-4"
            base_url = "https://api.x.ai/v1"
            context_window = 256000
            "#,
    )
    .unwrap();
    let mut cfg = config::Config::new_from_toml_cfg(&raw).unwrap();
    cfg.requirements.allowed_models.pin(
        crate::agent::config::AllowlistPin::List(vec!["grok-4".into()]),
        crate::config::RequirementSource::Unknown,
    );
    let catalog = resolve_model_catalog(&cfg, None);
    let Some(grok3) = catalog.get("grok-3") else {
        panic!("expected grok-3: {catalog:?}");
    };
    assert!(!grok3.info.user_selectable);
    let msg = allowlist_denied_message(&cfg);
    assert!(
        msg.contains("organization"),
        "set_session_model /model gate must use the fleet deny string: {msg}"
    );
    assert!(!msg.contains("allowed_models"));
}
#[tokio::test]
async fn refresh_if_new_etag_skips_when_same() {
    let mgr = test_manager();
    mgr.inner.catalog.write().etag = Some("\"abc123\"".to_string());
    mgr.refresh_if_new_etag("\"abc123\"".to_string()).await;
    assert_eq!(
        mgr.inner.catalog.read().etag.as_deref(),
        Some("\"abc123\""),
        "etag should remain unchanged when same"
    );
}
#[tokio::test]
async fn set_current_model_id_change_fires_watch_to_all_subscribers() {
    let mgr = test_manager();
    let mut rx_a = mgr.subscribe_model_switch();
    let mut rx_b = mgr.subscribe_model_switch();
    let initial_a = *rx_a.borrow_and_update();
    let initial_b = *rx_b.borrow_and_update();
    assert_eq!(initial_a, initial_b);
    mgr.set_current_model_id(acp::ModelId::new("default"));
    let same_id_ticked = tokio::time::timeout(std::time::Duration::from_millis(25), rx_a.changed())
        .await
        .is_ok();
    assert!(
        !same_id_ticked,
        "set_current_model_id(same id) must NOT bump the watch generation",
    );
    mgr.set_current_model_id(acp::ModelId::new("grok-4"));
    tokio::time::timeout(std::time::Duration::from_millis(100), rx_a.changed())
        .await
        .expect("rx_a saw the switch")
        .expect("watch channel still open");
    tokio::time::timeout(std::time::Duration::from_millis(100), rx_b.changed())
        .await
        .expect("rx_b saw the switch")
        .expect("watch channel still open");
    assert_ne!(*rx_a.borrow(), initial_a);
    assert_eq!(*rx_a.borrow(), *rx_b.borrow());
    assert!(mgr.model_switch_generation() > initial_a);
}
#[tokio::test]
async fn model_switch_generation_snapshot_reflects_current_state() {
    let mgr = test_manager();
    let start = mgr.model_switch_generation();
    mgr.set_current_model_id(acp::ModelId::new("grok-4"));
    assert_eq!(mgr.model_switch_generation(), start + 1);
    mgr.set_current_model_id(acp::ModelId::new("grok-4"));
    assert_eq!(mgr.model_switch_generation(), start + 1);
    mgr.set_current_model_id(acp::ModelId::new("grok-3"));
    assert_eq!(mgr.model_switch_generation(), start + 2);
}
#[test]
fn first_catalog_reselect_bumps_model_switch_watch() {
    let mgr = test_manager();
    let start = mgr.model_switch_generation();
    let cfg = config_from_toml("[models]\ndefault = \"grok-4.5\"");
    mgr.apply_refresh_result(&cfg, Some(make_prefetched(&["grok-4.5", "grok-4"])), None);
    assert_eq!(mgr.current_model_id().0.as_ref(), "grok-4.5");
    assert!(
        mgr.model_switch_generation() > start,
        "background reselection must fire the model-switch watch",
    );
}
#[test]
fn reselect_missing_current_model_bumps_watch() {
    let mgr = test_manager();
    let cfg = config::Config::default();
    mgr.apply_refresh_result(&cfg, Some(make_prefetched(&["grok-4", "grok-3"])), None);
    mgr.set_current_model_id(acp::ModelId::new("grok-4"));
    let start = mgr.model_switch_generation();
    mgr.apply_refresh_result(&cfg, Some(make_prefetched(&["grok-3"])), None);
    assert_ne!(mgr.current_model_id().0.as_ref(), "grok-4");
    assert!(
        mgr.model_switch_generation() > start,
        "reselecting away from a removed current model must fire the watch",
    );
}
#[test]
fn current_reasoning_effort_round_trip() {
    let mgr = test_manager();
    assert_eq!(mgr.current_reasoning_effort(), None);
    mgr.set_current_reasoning_effort(Some(ReasoningEffort::High));
    assert_eq!(mgr.current_reasoning_effort(), Some(ReasoningEffort::High));
    mgr.set_current_reasoning_effort(None);
    assert_eq!(mgr.current_reasoning_effort(), None);
}
#[test]
fn current_reasoning_effort_seeded_from_config() {
    let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
    let mut cfg = config::Config::default();
    cfg.models.default_reasoning_effort = Some(ReasoningEffort::Xhigh);
    let mgr = ModelsManager::new(
        None,
        IndexMap::new(),
        acp::ModelId::new("default"),
        auth_manager,
        cfg,
    );
    assert_eq!(mgr.current_reasoning_effort(), Some(ReasoningEffort::Xhigh),);
}
#[test]
fn default_reasoning_effort_only_stamps_supporting_model() {
    use indexmap::IndexMap;
    let mut cfg = config::Config::default();
    cfg.models.default = Some("reasoning-model".to_string());
    cfg.models.default_reasoning_effort = Some(ReasoningEffort::High);
    let mut prefetched = IndexMap::new();
    let mut reasoning_entry = make_model_entry("reasoning-model");
    reasoning_entry.info.supports_reasoning_effort = true;
    prefetched.insert("reasoning-model".to_string(), reasoning_entry);
    let catalog = resolve_model_catalog(&cfg, Some(prefetched));
    let Some(reasoning) = catalog.get("reasoning-model") else {
        panic!("expected reasoning-model: {catalog:?}");
    };
    assert_eq!(
        reasoning.info.reasoning_effort,
        Some(ReasoningEffort::High),
        "reasoning-supporting default model should be stamped",
    );
    let mut cfg = config::Config::default();
    cfg.models.default = Some("plain-model".to_string());
    cfg.models.default_reasoning_effort = Some(ReasoningEffort::High);
    let mut prefetched = IndexMap::new();
    prefetched.insert("plain-model".to_string(), make_model_entry("plain-model"));
    let catalog = resolve_model_catalog(&cfg, Some(prefetched));
    let Some(plain) = catalog.get("plain-model") else {
        panic!("expected plain-model: {catalog:?}");
    };
    assert_eq!(
        plain.info.reasoning_effort, None,
        "non-reasoning default model must NOT be stamped with persisted effort",
    );
}
#[test]
fn reasoning_effort_override_skips_models_that_do_not_offer_level() {
    use indexmap::IndexMap;
    use xai_grok_sampling_types::ReasoningEffortOption;
    let cfg = config::Config {
        reasoning_effort_override: Some(ReasoningEffort::None),
        ..Default::default()
    };
    let mut prefetched = IndexMap::new();
    let mut no_none = make_model_entry("grok-4.5");
    no_none.info.supports_reasoning_effort = true;
    no_none.info.reasoning_efforts = vec![ReasoningEffortOption {
        id: "high".into(),
        value: ReasoningEffort::High,
        label: "High".into(),
        description: None,
        default: true,
    }];
    no_none.info.reasoning_effort = Some(ReasoningEffort::High);
    prefetched.insert("grok-4.5".to_string(), no_none);
    let mut with_none = make_model_entry("legacy-none");
    with_none.info.supports_reasoning_effort = true;
    with_none.info.reasoning_efforts = vec![ReasoningEffortOption {
        id: "none".into(),
        value: ReasoningEffort::None,
        label: "None".into(),
        description: None,
        default: true,
    }];
    prefetched.insert("legacy-none".to_string(), with_none);
    let catalog = resolve_model_catalog(&cfg, Some(prefetched));
    let Some(grok45) = catalog.get("grok-4.5") else {
        panic!("expected grok-4.5: {catalog:?}");
    };
    assert_eq!(
        grok45.info.reasoning_effort,
        Some(ReasoningEffort::High),
        "--effort none must not stamp onto models that do not offer none"
    );
    let Some(legacy) = catalog.get("legacy-none") else {
        panic!("expected legacy-none: {catalog:?}");
    };
    assert_eq!(
        legacy.info.reasoning_effort,
        Some(ReasoningEffort::None),
        "models that list none should still accept the override"
    );
}
#[test]
fn config_menu_only_model_derives_support_and_default() {
    let mut cfg = config::Config::default();
    cfg.config_models.insert(
        "menu-only".to_string(),
        config::ConfigModelOverride {
            reasoning_efforts: vec![
                ReasoningEffortOption {
                    id: "balanced".to_string(),
                    value: ReasoningEffort::Medium,
                    label: "Balanced".to_string(),
                    description: None,
                    default: false,
                },
                ReasoningEffortOption {
                    id: "deep".to_string(),
                    value: ReasoningEffort::Xhigh,
                    label: "Deep".to_string(),
                    description: None,
                    default: true,
                },
            ],
            ..Default::default()
        },
    );
    cfg.config_models
        .insert("plain".to_string(), config::ConfigModelOverride::default());
    let catalog = resolve_model_catalog(&cfg, None);
    let Some(menu_only) = catalog.get("menu-only") else {
        panic!("expected menu-only: {catalog:?}");
    };
    let info = &menu_only.info;
    assert!(
        info.supports_reasoning_effort,
        "menu-only model must derive support"
    );
    assert_eq!(
        info.reasoning_effort,
        Some(ReasoningEffort::Xhigh),
        "derived default = marked-default option value"
    );
    let Some(plain) = catalog.get("plain") else {
        panic!("expected plain: {catalog:?}");
    };
    assert!(!plain.info.supports_reasoning_effort);
    assert_eq!(plain.info.reasoning_effort, None);
    let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
    let mgr = ModelsManager::new(
        None,
        catalog,
        acp::ModelId::new("menu-only"),
        auth_manager,
        cfg,
    );
    assert!(mgr.model_supports_reasoning_effort("menu-only"));
    assert_eq!(
        mgr.model_default_reasoning_effort("menu-only"),
        Some(ReasoningEffort::Xhigh)
    );
    assert_eq!(mgr.model_reasoning_efforts("menu-only").len(), 2);
    assert!(!mgr.model_supports_reasoning_effort("plain"));
    assert_eq!(mgr.model_default_reasoning_effort("plain"), None);
    mgr.set_current_model_id(acp::ModelId::new("plain"));
    assert_eq!(mgr.current_model_id().0.as_ref(), "plain");
    assert_eq!(mgr.model_reasoning_efforts("menu-only").len(), 2);
    assert!(mgr.model_reasoning_efforts("plain").is_empty());
}
#[test]
fn cli_reasoning_effort_override_only_stamps_supporting_models() {
    use indexmap::IndexMap;
    let cfg = config::Config {
        reasoning_effort_override: Some(ReasoningEffort::High),
        ..config::Config::default()
    };
    let mut prefetched = IndexMap::new();
    let mut reasoning_entry = make_model_entry("reasoning-model");
    reasoning_entry.info.supports_reasoning_effort = true;
    prefetched.insert("reasoning-model".to_string(), reasoning_entry);
    prefetched.insert("plain-model".to_string(), make_model_entry("plain-model"));
    let catalog = resolve_model_catalog(&cfg, Some(prefetched));
    let Some(reasoning) = catalog.get("reasoning-model") else {
        panic!("expected reasoning-model: {catalog:?}");
    };
    assert_eq!(
        reasoning.info.reasoning_effort,
        Some(ReasoningEffort::High),
        "reasoning-supporting model should be stamped",
    );
    let Some(plain) = catalog.get("plain-model") else {
        panic!("expected plain-model: {catalog:?}");
    };
    assert_eq!(
        plain.info.reasoning_effort, None,
        "non-reasoning model must NOT be stamped",
    );
}
#[test]
fn apply_refresh_result_only_updates_etag_on_success() {
    let mgr = test_manager();
    let cfg = config::Config::default();
    mgr.inner.catalog.write().etag = Some("\"old\"".to_string());
    assert!(
        !mgr.apply_refresh_result(&cfg, None, Some("\"new\"".to_string())),
        "failed refresh should report no update"
    );
    assert_eq!(
        mgr.inner.catalog.read().etag.as_deref(),
        Some("\"old\""),
        "etag should remain unchanged when refresh fails"
    );
    assert!(
        mgr.prefetched().is_none(),
        "prefetched models should stay unchanged"
    );
    assert!(
        !mgr.has_fetched_real_catalog(),
        "failed refresh must not flip has_fetched_real_catalog"
    );
}
fn make_model_entry(model_id: &str) -> ModelEntry {
    ModelEntry {
        info: config::ModelInfo::fallback(model_id),
        mtls_cert_dir: None,
        api_key: None,
        env_key: None,
        auth_provider: None,
        api_base_url: None,
        api_key_slot: None,
    }
}
fn make_prefetched(ids: &[&str]) -> IndexMap<String, ModelEntry> {
    ids.iter()
        .map(|id| (id.to_string(), make_model_entry(id)))
        .collect()
}
/// `models` as a read of a cache that stored them now, with no ETag.
fn cached(models: IndexMap<String, ModelEntry>) -> ModelsPrefetch<ModelEntry> {
    ModelsPrefetch::Cached(CacheResult {
        models,
        etag: None,
        fetched: FetchStamp::sent_at(Utc::now()),
    })
}
#[test]
fn spawn_background_refresh_is_noop_when_real_catalog_present() {
    let mgr = test_manager();
    mgr.inner.catalog.write().has_fetched_real_catalog = true;
    mgr.spawn_background_refresh_inner(true);
    assert!(mgr.has_fetched_real_catalog());
}
#[tokio::test(flavor = "current_thread")]
async fn spawn_background_refresh_never_blocks_on_a_hanging_endpoint() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;
    struct NeverResolvingEndpoint {
        polled: Arc<AtomicBool>,
        dispatched: Arc<Notify>,
    }
    impl ModelsEndpoint for NeverResolvingEndpoint {
        fn fetch_models(
            &self,
            _endpoints: config::EndpointsConfig,
            _auth: Option<GrokAuth>,
            _fetch_auth: ModelFetchAuth,
        ) -> ModelsFetchFuture {
            let polled = self.polled.clone();
            let dispatched = self.dispatched.clone();
            Box::pin(async move {
                polled.store(true, Ordering::SeqCst);
                dispatched.notify_one();
                std::future::pending().await
            })
        }
    }
    let polled = Arc::new(AtomicBool::new(false));
    let dispatched = Arc::new(Notify::new());
    let tmp = tempfile::TempDir::new().unwrap();
    let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
    let mgr = ModelsManagerBuilder::new(
        None,
        make_prefetched(&["grok-4", "grok-4.5"]),
        acp::ModelId::new("grok-4.5"),
        auth_manager,
        config_from_toml("[models]\ndefault = \"grok-4.5\""),
    )
    .endpoint(Arc::new(NeverResolvingEndpoint {
        polled: polled.clone(),
        dispatched: dispatched.clone(),
    }))
    .cache(test_cache_manager(tmp.path()))
    .build();
    mgr.spawn_background_refresh_inner(true);
    assert!(
        !polled.load(Ordering::SeqCst),
        "fetch ran inline on the readiness path; it must be spawned",
    );
    tokio::time::timeout(std::time::Duration::from_secs(30), dispatched.notified())
        .await
        .expect("background refresh was never dispatched");
}
#[test]
fn from_config_without_prefetch_produces_usable_catalog() {
    let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
    let cfg = config::Config::default();
    let mgr = ModelsManager::from_config(&cfg, None, auth_manager).unwrap();
    let cat = mgr.inner.catalog.read();
    let catalog = &cat.models;
    assert!(
        !catalog.is_empty(),
        "zero-network boot must produce at least one model in the internal catalog"
    );
    let default = mgr.current_model_id();
    assert!(
        catalog.contains_key(default.0.as_ref()),
        "default model {:?} not in internal catalog: {:?}",
        default,
        catalog.keys().collect::<Vec<_>>()
    );
    drop(cat);
    assert!(
        !mgr.has_fetched_real_catalog(),
        "cold-cache boot must not claim a real catalog"
    );
}
#[test]
#[serial]
fn rows_the_previous_build_cached_serve_with_unknown_image_flags_until_a_fetch_replaces_them() {
    let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
    let cfg = config::Config::default();
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    let scope = resolve_models_cache_scope(
        &cfg.endpoints,
        ModelFetchAuth::resolve(&cfg.endpoints, false),
        None,
    );
    let mut rows = make_prefetched(&["grok-previous"]);
    rows["grok-previous"].info.supports_images = Some(false);
    rows["grok-previous"].info.extra_body_reasoning_effort = true;
    rows["grok-previous"].info.discovery_base_url = Some("http://gw/v1".to_owned());
    cache.persist(
        &rows,
        Some("etag-previous"),
        &previous_models_cache_scope(&scope).expect("this build's mark"),
        FetchStamp::sent_at(Utc::now()),
    );

    let mgr =
        ModelsManager::from_config_with(&cfg, None, auth_manager, cache, Arc::new(FailingEndpoint))
            .unwrap();
    let previous = mgr.models().get("grok-previous").cloned();
    assert_eq!(
        previous.map(|entry| entry.info.supports_images),
        Some(None),
        "the previous build's row serves, its image flag unknown"
    );
    assert!(
        !mgr.reads_extra_body_effort("grok-previous", "http://gw/v1"),
        "the previous build bound the effort to the list URL it asked, not the one that served it"
    );
    assert!(mgr.needs_fetch(), "a fetch must still replace them");
    assert!(mgr.inner.catalog.read().etag.is_none());

    let mut fresh = make_prefetched(&["grok-fresh"]);
    fresh["grok-fresh"].info.supports_images = Some(false);
    fresh["grok-fresh"].info.extra_body_reasoning_effort = true;
    fresh["grok-fresh"].info.discovery_base_url = Some("http://gw/v1".to_owned());
    assert!(mgr.apply_refresh_result(&cfg, Some(fresh), None));
    let models = mgr.models();
    assert!(!models.contains_key("grok-previous"));
    assert_eq!(models["grok-fresh"].info.supports_images, Some(false));
    assert!(mgr.reads_extra_body_effort("grok-fresh", "http://gw/v1"));
    assert!(!mgr.needs_fetch());
}
type ScriptedReplies =
    Arc<parking_lot::Mutex<std::collections::VecDeque<Option<IndexMap<String, ModelEntry>>>>>;
/// Answers each fetch with the next reply, then with a failure.
struct ScriptedEndpoint {
    calls: Arc<std::sync::atomic::AtomicUsize>,
    replies: ScriptedReplies,
}
impl ModelsEndpoint for ScriptedEndpoint {
    fn fetch_models(
        &self,
        _endpoints: config::EndpointsConfig,
        _auth: Option<GrokAuth>,
        _fetch_auth: ModelFetchAuth,
    ) -> ModelsFetchFuture {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let reply = self
            .replies
            .lock()
            .pop_front()
            .flatten()
            .map_or(ModelsPrefetch::Unavailable, cached);
        Box::pin(async move { reply })
    }
}
/// A manager built from `rows` cached under `scope`, and the Task schema an inheritance-enabled session latches on it.
async fn latched_from_cache(
    cfg: &config::Config,
    scope: &ModelsCacheScope,
    rows: &IndexMap<String, ModelEntry>,
    endpoint: Arc<dyn ModelsEndpoint>,
) -> (
    ModelsManager,
    crate::agent::remote_config::task_model_policy::TaskModelPresentation,
) {
    use crate::agent::remote_config::task_model_policy::{
        TaskModelPolicyInputs, latch_task_model_presentation,
    };
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    cache.persist(
        rows,
        Some("etag-cached"),
        scope,
        FetchStamp::sent_at(Utc::now()),
    );
    let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
    let mgr = ModelsManager::from_config_with(cfg, None, auth_manager, cache, endpoint).unwrap();
    let inputs = TaskModelPolicyInputs {
        inheritance: config::Resolved::new(true, config::ConfigSource::Default),
        remote_fetch_enabled: true,
        forked_selection: None,
    };
    let latched = latch_task_model_presentation(&mgr, &inputs).await;
    (mgr, latched)
}
/// The previous build's rows rule model policy and the Task schema as a fresh catalog does, while the listing is
/// down; the background fetch for their image flags still runs, and a later fetch that succeeds fills the flags.
#[tokio::test]
#[serial]
async fn rows_the_previous_build_cached_latch_the_task_schema_a_fresh_catalog_latches() {
    use crate::agent::remote_config::task_model_policy::TaskModelSelection;
    let cfg = config::Config::default();
    let scope = resolve_models_cache_scope(
        &cfg.endpoints,
        ModelFetchAuth::resolve(&cfg.endpoints, false),
        None,
    );
    let mut rows = make_prefetched(&["grok-cached"]);
    rows["grok-cached"].info.model_family = Some("xai".to_owned());
    let (_, fresh) = latched_from_cache(&cfg, &scope, &rows, Arc::new(FailingEndpoint)).await;
    assert_eq!(fresh.selection, TaskModelSelection::Inherited);

    let mut listed = rows.clone();
    listed["grok-cached"].info.supports_images = Some(false);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let replies = Arc::new(parking_lot::Mutex::new(std::collections::VecDeque::from([
        None,
        Some(listed),
    ])));
    let (mgr, latched) = latched_from_cache(
        &cfg,
        &previous_models_cache_scope(&scope).expect("this build's mark"),
        &rows,
        Arc::new(ScriptedEndpoint {
            calls: calls.clone(),
            replies,
        }),
    )
    .await;
    assert_eq!(
        latched, fresh,
        "an inheritance-enabled session latches the Task schema of a fresh catalog"
    );

    mgr.spawn_background_refresh_inner(true);
    for _ in 0..500 {
        if calls.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the fetch for the image flags runs, and the listing is down"
    );
    assert_eq!(mgr.models()["grok-cached"].info.supports_images, None);
    assert_eq!(
        mgr.task_model_catalog_snapshot(true).authority,
        CatalogAuthority::Complete
    );

    mgr.fetch_and_apply_inner(true).await;
    assert_eq!(
        mgr.models()["grok-cached"].info.supports_images,
        Some(false),
        "a later fetch fills the flag"
    );
}
/// Notifies `started` as each fetch begins, then answers it with `reply` once `release` is notified, through `cache`
/// as the production transport does.
struct GatedEndpoint {
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    reply: IndexMap<String, ModelEntry>,
    cache: ModelsCacheManager,
}
impl ModelsEndpoint for GatedEndpoint {
    fn fetch_models(
        &self,
        endpoints: config::EndpointsConfig,
        auth: Option<GrokAuth>,
        fetch_auth: ModelFetchAuth,
    ) -> ModelsFetchFuture {
        self.started.notify_one();
        let release = self.release.clone();
        let reply = self.reply.clone();
        let cache = self.cache.clone();
        let scope = resolve_models_cache_scope(&endpoints, fetch_auth, auth.as_ref());
        Box::pin(async move {
            release.notified().await;
            super::super::catalog_cache::fetch_catalog(&cache, &scope, true, || Some((reply, None)))
        })
    }
}
/// A manager on the rows the previous build cached for `cfg`, whose fetches answer the same rows listed text-only
/// through a [`GatedEndpoint`] on `started` and `release`.
fn upgrading_previous_cache(
    cfg: &config::Config,
    started: &Arc<tokio::sync::Notify>,
    release: &Arc<tokio::sync::Notify>,
) -> (ModelsManager, tempfile::TempDir) {
    let scope = resolve_models_cache_scope(
        &cfg.endpoints,
        ModelFetchAuth::resolve(&cfg.endpoints, false),
        None,
    );
    let rows = make_prefetched(&["grok-cached", "grok-other"]);
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    cache.persist(
        &rows,
        Some("etag-previous"),
        &previous_models_cache_scope(&scope).expect("this build's mark"),
        FetchStamp::sent_at(Utc::now()),
    );
    let mut listed = rows;
    listed["grok-cached"].info.supports_images = Some(false);
    let endpoint = GatedEndpoint {
        started: started.clone(),
        release: release.clone(),
        reply: listed,
        cache: cache.clone(),
    };
    let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
    let mgr = ModelsManager::from_config_with(cfg, None, auth_manager, cache, Arc::new(endpoint))
        .unwrap();
    (mgr, tmp)
}
/// A model config reload that lands while the fetch for the previous build's rows runs still holds once the fetch
/// lands: the fetched rows resolve against the config of that moment, not the one the fetch began under.
#[tokio::test]
#[serial]
async fn a_config_reload_during_the_cache_upgrade_fetch_holds_after_it() {
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (mgr, _tmp) = upgrading_previous_cache(&config::Config::default(), &started, &release);
    let policy = |mgr: &ModelsManager| {
        let models = mgr.models();
        (
            models["grok-cached"].info.name.clone(),
            models["grok-other"].info.user_selectable,
        )
    };
    assert_eq!(policy(&mgr), (None, true));

    mgr.spawn_background_refresh_inner(true);
    started.notified().await;
    mgr.apply_config(config_from_toml(
        r#"
            [models]
            allowed_models = ["grok-cached"]
            [model.grok-cached]
            name = "Reloaded"
            "#,
    ))
    .await;
    let reloaded = (Some("Reloaded".to_owned()), false);
    assert_eq!(policy(&mgr), reloaded, "the reload applies at once");

    release.notify_one();
    for _ in 0..500 {
        if !mgr.needs_fetch() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        mgr.models()["grok-cached"].info.supports_images,
        Some(false),
        "the fetch landed"
    );
    assert_eq!(
        policy(&mgr),
        reloaded,
        "the override and the allowlist hold after the fetch"
    );
}
/// A fetch begun for one models endpoint is dropped, on disk and in memory, when a reload moves the list elsewhere
/// while it runs; the next fetch, for the new endpoint, lands in both.
#[tokio::test]
#[serial]
async fn a_fetch_begun_for_an_endpoint_a_reload_left_is_dropped() {
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (mgr, _tmp) = upgrading_previous_cache(&config::Config::default(), &started, &release);
    let on_disk = || std::fs::read(&mgr.inner.cache.path).expect("the previous build's cache");
    let before = on_disk();

    let fetch = tokio::spawn({
        let mgr = mgr.clone();
        async move { mgr.fetch_and_apply_inner(true).await }
    });
    started.notified().await;
    mgr.apply_config(config_from_toml(
        r#"
            [endpoints]
            models_list_url = "http://127.0.0.1:9/v1/models"
            "#,
    ))
    .await;
    release.notify_one();
    fetch.await.unwrap();
    assert_eq!(
        mgr.models()["grok-cached"].info.supports_images,
        None,
        "rows listed for the endpoint the reload left"
    );
    assert!(mgr.needs_fetch(), "the next refresh still runs");
    assert!(
        on_disk() == before,
        "the dropped fetch left the disk cache as it was"
    );

    release.notify_one();
    mgr.fetch_and_apply_inner(true).await;
    assert_eq!(
        mgr.models()["grok-cached"].info.supports_images,
        Some(false),
        "a fetch for the current endpoint lands"
    );
    assert!(!mgr.needs_fetch());
    let cached = mgr
        .inner
        .cache
        .load_fresh(&mgr.cache_scope())
        .expect("the current endpoint's rows are cached");
    assert_eq!(
        cached.models["grok-cached"].info.supports_images,
        Some(false)
    );
}
/// Answers each fetch with the next queued reply once that reply's gate opens.
#[derive(Default)]
struct QueuedEndpoint {
    started: Arc<tokio::sync::Notify>,
    replies: parking_lot::Mutex<
        std::collections::VecDeque<(ModelsPrefetch<ModelEntry>, Arc<tokio::sync::Notify>)>,
    >,
}
impl ModelsEndpoint for QueuedEndpoint {
    fn fetch_models(
        &self,
        _endpoints: config::EndpointsConfig,
        _auth: Option<GrokAuth>,
        _fetch_auth: ModelFetchAuth,
    ) -> ModelsFetchFuture {
        let (reply, gate) = self.replies.lock().pop_front().expect("a queued reply");
        self.started.notify_one();
        Box::pin(async move {
            gate.notified().await;
            reply
        })
    }
}
/// A cold manager whose background fetches answer from a [`QueuedEndpoint`], over its own disk cache.
struct CatalogRace {
    mgr: ModelsManager,
    endpoint: Arc<QueuedEndpoint>,
    cache: ModelsCacheManager,
    _tmp: tempfile::TempDir,
}
impl CatalogRace {
    fn new() -> Self {
        Self::with_ttl(CACHE_TTL)
    }

    /// [`Self::new`] over a cache whose entries stay fresh for `ttl`.
    fn with_ttl(ttl: std::time::Duration) -> Self {
        let tmp = tempfile::TempDir::new().unwrap();
        let cache = ModelsCacheManager::at(tmp.path().join(MODELS_CACHE_FILE), ttl);
        let endpoint = Arc::new(QueuedEndpoint::default());
        let auth_manager = Arc::new(AuthManager::new(GrokComConfig::default()));
        let mgr = ModelsManagerBuilder::new(
            None,
            IndexMap::new(),
            acp::ModelId::new("default"),
            auth_manager,
            config::Config::default(),
        )
        .endpoint(endpoint.clone())
        .cache(cache.clone())
        .build();
        Self {
            mgr,
            endpoint,
            cache,
            _tmp: tmp,
        }
    }

    /// `ids` fetched now with their [`etag_of`], unwritten, as the production transport hands a fetch back.
    fn fetched(&self, ids: &[&str]) -> ModelsPrefetch<ModelEntry> {
        let fetched = super::super::catalog_cache::fetch_catalog(
            &self.cache,
            &self.mgr.cache_scope(),
            true,
            || Some((make_prefetched(ids), Some(etag_of(ids)))),
        );
        assert!(matches!(fetched, ModelsPrefetch::Fetched(_)));
        fetched
    }

    /// Begins the catalog retry (else the etag refresh), which gets `reply` once the returned gate opens.
    async fn begin(
        &self,
        retry: bool,
        reply: ModelsPrefetch<ModelEntry>,
    ) -> (
        Arc<tokio::sync::Notify>,
        Option<tokio::task::JoinHandle<()>>,
    ) {
        let gate = Arc::new(tokio::sync::Notify::new());
        self.endpoint
            .replies
            .lock()
            .push_back((reply, gate.clone()));
        let started = self.endpoint.started.notified();
        let retry = retry.then(|| {
            let mgr = self.mgr.clone();
            tokio::spawn(async move { mgr.fetch_and_apply_inner(true).await })
        });
        if retry.is_none() {
            self.mgr.spawn_fetch_inner(true);
        }
        started.await;
        // The next stamp must be later than this one.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        (gate, retry)
    }

    async fn land(
        &self,
        (gate, retry): (
            Arc<tokio::sync::Notify>,
            Option<tokio::task::JoinHandle<()>>,
        ),
    ) {
        gate.notify_one();
        match retry {
            Some(retry) => retry.await.unwrap(),
            None => {
                for _ in 0..500 {
                    if !self.mgr.inner.refresh_in_flight.load(Ordering::Acquire) {
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                panic!("the etag refresh never landed");
            }
        }
    }

    fn memory(&self) -> Option<(BTreeSet<String>, Option<String>)> {
        let cat = self.mgr.inner.catalog.read();
        let prefetched = cat.prefetched.clone()?;
        Some((prefetched.into_keys().collect(), cat.etag.clone()))
    }

    fn disk(&self) -> Option<(BTreeSet<String>, Option<String>)> {
        let cached = self.cache.load_fresh(&self.mgr.cache_scope())?;
        Some((cached.models.into_keys().collect(), cached.etag))
    }
}
/// The ETag a test response carries with `ids`, so rows and their ETag can be matched wherever they land.
fn etag_of(ids: &[&str]) -> String {
    format!("etag:{}", ids.join(","))
}
/// `ids` with the ETag their response carried, as [`CatalogRace::memory`] and [`CatalogRace::disk`] read them.
fn catalog(ids: &[&str]) -> Option<(BTreeSet<String>, Option<String>)> {
    Some((
        ids.iter().map(|id| id.to_string()).collect(),
        Some(etag_of(ids)),
    ))
}
/// A disk-cache reload from `cache`, read in place.
fn reload_from(mgr: &ModelsManager, cache: &ModelsCacheManager) {
    let scope = mgr.cache_scope();
    let cached = cache.load_fresh(&scope);
    mgr.apply_disk_cache(scope, cached);
}
/// Two background fetches that overlap publish in the order they were sent, whichever lands first: disk and memory end
/// on the rows sent last, with the ETag their own response carried. Rows a refresh reads from the cache keep the ETag
/// they were stored with.
#[tokio::test]
#[serial]
async fn overlapping_fetches_end_on_the_one_sent_last_with_its_own_etag() {
    for older_is_retry in [true, false] {
        for older_lands_first in [true, false] {
            let race = CatalogRace::new();
            let older = race
                .begin(older_is_retry, race.fetched(&["grok-older"]))
                .await;
            let newer = race
                .begin(!older_is_retry, race.fetched(&["grok-newer"]))
                .await;
            let (first, last) = if older_lands_first {
                (older, newer)
            } else {
                (newer, older)
            };
            race.land(first).await;
            race.land(last).await;
            let case =
                format!("older is the retry: {older_is_retry}, lands first: {older_lands_first}");
            assert_eq!(race.disk(), catalog(&["grok-newer"]), "{case}");
            assert_eq!(race.memory(), race.disk(), "{case}");
        }
    }

    let race = CatalogRace::new();
    let ModelsPrefetch::Fetched(write) = race.fetched(&["grok-stored"]) else {
        unreachable!("a fresh fetch");
    };
    assert_eq!(write.store(), Persisted::Written);
    let reread = super::super::catalog_cache::fetch_catalog(
        &race.cache,
        &race.mgr.cache_scope(),
        true,
        || None,
    );
    assert!(matches!(reread, ModelsPrefetch::Cached(_)));
    race.land(race.begin(false, reread).await).await;
    assert_eq!(
        race.memory(),
        catalog(&["grok-stored"]),
        "rows the etag refresh read from the cache"
    );
}
/// A background fetch that read the cache before a newer catalog for its scope landed, from a fetch or a disk reload,
/// changes neither the disk nor memory; and a fetch the disk refuses as older gives way to the disk's newer rows.
#[tokio::test]
#[serial]
async fn a_fetch_older_than_the_live_catalog_changes_neither_disk_nor_memory() {
    let race = CatalogRace::new();
    let late = race
        .begin(true, cached(make_prefetched(&["grok-cached"])))
        .await;
    let early = race.begin(false, race.fetched(&["grok-newer"])).await;
    race.land(early).await;
    race.land(late).await;
    assert_eq!(race.disk(), catalog(&["grok-newer"]));
    assert_eq!(
        race.memory(),
        race.disk(),
        "rows read from the cache before it"
    );

    let race = CatalogRace::new();
    let late = race
        .begin(true, cached(make_prefetched(&["grok-cached"])))
        .await;
    let ModelsPrefetch::Fetched(write) = race.fetched(&["grok-newer"]) else {
        unreachable!("a fresh fetch");
    };
    assert_eq!(write.store(), Persisted::Written);
    race.mgr.reload_from_disk_cache().await;
    race.land(late).await;
    assert_eq!(race.disk(), catalog(&["grok-newer"]));
    assert_eq!(
        race.memory(),
        race.disk(),
        "rows read from the cache before a reload of newer ones"
    );

    let race = CatalogRace::new();
    let late = race.begin(true, race.fetched(&["grok-older"])).await;
    race.cache.persist(
        &make_prefetched(&["grok-elsewhere"]),
        Some(&etag_of(&["grok-elsewhere"])),
        &race.mgr.cache_scope(),
        FetchStamp::sent_at(Utc::now()),
    );
    race.land(late).await;
    assert_eq!(race.disk(), catalog(&["grok-elsewhere"]));
    assert_eq!(race.memory(), race.disk(), "the disk refused the rows");
}
/// A fetch whose cache write fails still serves its rows, while the cache keeps the older entry it held: a disk reload
/// never puts the older rows back, and a response whose ETag matches the new rows writes them again instead of renewing
/// that entry.
#[cfg(unix)]
#[tokio::test]
#[serial]
async fn a_failed_cache_write_serves_its_rows_and_the_older_entry_never_comes_back() {
    use std::os::unix::fs::PermissionsExt;
    let race = CatalogRace::new();
    let old = race.fetched(&["grok-old"]);
    let new = race.fetched(&["grok-new"]);
    race.land(race.begin(true, old).await).await;
    assert_eq!(race.disk(), catalog(&["grok-old"]));
    let dir = race.cache.path.parent().unwrap().to_path_buf();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    race.land(race.begin(true, new).await).await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(race.disk(), catalog(&["grok-old"]), "the write failed");
    assert_eq!(race.memory(), catalog(&["grok-new"]), "the fetch serves");

    race.mgr.reload_from_disk_cache().await;
    assert_eq!(
        race.memory(),
        catalog(&["grok-new"]),
        "a disk reload of the older entry"
    );

    race.mgr.refresh_if_new_etag(etag_of(&["grok-new"])).await;
    assert_eq!(
        race.disk(),
        catalog(&["grok-new"]),
        "a response with the new rows' ETag"
    );
    assert_eq!(race.memory(), race.disk());
}
/// Rows whose cache write failed are written by the first reply naming their ETag once the disk takes writes again, and
/// that entry reads back fresh, however long the rows served from memory only.
#[cfg(unix)]
#[tokio::test]
#[serial]
async fn a_cache_entry_written_again_reads_back_fresh() {
    use std::os::unix::fs::PermissionsExt;
    let ttl = std::time::Duration::from_secs(1);
    let race = CatalogRace::with_ttl(ttl);
    let rows = race.fetched(&["grok-new"]);
    let dir = race.cache.path.parent().unwrap().to_path_buf();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    race.land(race.begin(true, rows).await).await;
    assert_eq!(race.disk(), None, "the write failed");
    assert_eq!(race.memory(), catalog(&["grok-new"]), "the fetch serves");
    tokio::time::sleep(ttl + std::time::Duration::from_millis(200)).await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    race.mgr.refresh_if_new_etag(etag_of(&["grok-new"])).await;
    assert!(race.cache.path.exists(), "nothing written");
    assert_eq!(
        race.disk(),
        catalog(&["grok-new"]),
        "the entry a reply naming the rows' ETag wrote"
    );
}
/// When the cache file was last renewed, if ever.
fn renewed_at(cache: &ModelsCacheManager) -> Option<chrono::DateTime<Utc>> {
    let bytes = std::fs::read(&cache.path).expect("a cache file");
    serde_json::from_slice::<ModelsCache>(&bytes)
        .expect("a cache entry")
        .renewed_at
}
/// A reply whose ETag names the rows in use renews only their cache entry: rows a disk reload installs after the ETag
/// matched, before the renewal, keep their entry as it was written.
#[tokio::test]
#[serial]
async fn an_etag_match_renews_only_the_rows_it_matched() {
    let race = CatalogRace::new();
    let a = race.fetched(&["grok-a"]);
    let ModelsPrefetch::Fetched(b) = race.fetched(&["grok-b"]) else {
        unreachable!("a fresh fetch");
    };
    race.land(race.begin(true, a).await).await;
    *race.mgr.inner.etag_matched.lock() = Some(Box::new({
        let mgr = race.mgr.clone();
        let cache = race.cache.clone();
        move || {
            assert_eq!(b.store(), Persisted::Written);
            reload_from(&mgr, &cache);
        }
    }));
    race.mgr.refresh_if_new_etag(etag_of(&["grok-a"])).await;
    assert_eq!(race.memory(), catalog(&["grok-b"]), "the reload landed");
    assert_eq!(race.disk(), race.memory());
    assert_eq!(
        renewed_at(&race.cache),
        None,
        "a reply naming grok-a renewed grok-b"
    );
}
/// A disk-cache write the home volume holds up leaves the event loop free: another task on the same runtime runs while
/// the write waits, and the fetch lands in disk and memory once the write ends.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
#[serial]
async fn a_held_cache_write_leaves_the_event_loop_free() {
    let race = CatalogRace::new();
    let reply = race.fetched(&["grok-held"]);
    // The write reads the cache file first; a FIFO there holds that read until its writer closes.
    nix::unistd::mkfifo(&race.cache.path, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let released = Arc::new(AtomicBool::new(false));
    let (held_tx, held_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn({
        let path = race.cache.path.clone();
        let released = released.clone();
        move || {
            let fifo = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            let _ = held_tx.send(());
            let _ = release_rx.recv_timeout(std::time::Duration::from_secs(5));
            released.store(true, Ordering::SeqCst);
            drop(fifo);
        }
    });

    let (gate, retry) = race.begin(true, reply).await;
    gate.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(10), held_rx)
        .await
        .expect("the write never reached the cache file")
        .unwrap();
    let ran_while_held = tokio::spawn({
        let released = released.clone();
        async move { !released.load(Ordering::SeqCst) }
    })
    .await
    .unwrap();
    let _ = release_tx.send(());
    retry.expect("the retry").await.unwrap();
    holder.join().unwrap();

    assert!(ran_while_held, "a task waited on the cache write");
    assert_eq!(race.disk(), catalog(&["grok-held"]));
    assert_eq!(race.memory(), race.disk());
}
/// A disk-cache reload the home volume holds up leaves the event loop free too: another task runs while the read
/// waits, and the rows land in memory once the read ends.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
#[serial]
async fn a_held_cache_read_leaves_the_event_loop_free() {
    let race = CatalogRace::new();
    let ModelsPrefetch::Fetched(write) = race.fetched(&["grok-held"]) else {
        unreachable!("a fresh fetch");
    };
    assert_eq!(write.store(), Persisted::Written);
    let bytes = std::fs::read(&race.cache.path).unwrap();
    std::fs::remove_file(&race.cache.path).unwrap();
    // A FIFO holds the reload's read until its writer sends the rows and closes.
    nix::unistd::mkfifo(&race.cache.path, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let released = Arc::new(AtomicBool::new(false));
    let (held_tx, held_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn({
        let path = race.cache.path.clone();
        let released = released.clone();
        move || {
            use std::io::Write;
            let mut fifo = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            let _ = held_tx.send(());
            let _ = release_rx.recv_timeout(std::time::Duration::from_secs(5));
            released.store(true, Ordering::SeqCst);
            fifo.write_all(&bytes).unwrap();
        }
    });

    let reload = tokio::spawn({
        let mgr = race.mgr.clone();
        async move { mgr.reload_from_disk_cache().await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), held_rx)
        .await
        .expect("the reload never reached the cache file")
        .unwrap();
    let ran_while_held = tokio::spawn({
        let released = released.clone();
        async move { !released.load(Ordering::SeqCst) }
    })
    .await
    .unwrap();
    let _ = release_tx.send(());
    reload.await.unwrap();
    holder.join().unwrap();

    assert!(ran_while_held, "a task waited on the cache read");
    assert_eq!(race.memory(), catalog(&["grok-held"]));
}
/// A FIFO in place of the cache file: the first open for reading waits until `release` sends, then reads `bytes`.
#[cfg(unix)]
struct HeldCacheFile {
    held: tokio::sync::oneshot::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
    holder: std::thread::JoinHandle<()>,
}
#[cfg(unix)]
impl HeldCacheFile {
    fn new(cache: &ModelsCacheManager, bytes: Vec<u8>) -> Self {
        nix::unistd::mkfifo(&cache.path, nix::sys::stat::Mode::S_IRWXU).unwrap();
        let (held_tx, held) = tokio::sync::oneshot::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn({
            let path = cache.path.clone();
            move || {
                use std::io::Write;
                let mut fifo = std::fs::OpenOptions::new().write(true).open(path).unwrap();
                let _ = held_tx.send(());
                let _ = release_rx.recv_timeout(std::time::Duration::from_secs(10));
                fifo.write_all(&bytes).unwrap();
            }
        });
        Self {
            held,
            release,
            holder,
        }
    }

    /// Waits until a reader opened the file.
    async fn reached(&mut self) {
        tokio::time::timeout(std::time::Duration::from_secs(10), &mut self.held)
            .await
            .expect("nothing read the cache file")
            .unwrap();
    }

    fn release(self) {
        let _ = self.release.send(());
        self.holder.join().unwrap();
    }
}
/// A model override for `grok-held`.
#[cfg(unix)]
const RENAME_HELD: &str = r#"
    [model.grok-held]
    name = "Reloaded"
"#;
/// A config reload of `toml`, which must land while the cache file is held.
#[cfg(unix)]
async fn reload_config_while_held(mgr: &ModelsManager, toml: &str, what: &str) {
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        mgr.apply_config(config_from_toml(toml)),
    )
    .await
    .unwrap_or_else(|_| panic!("the config reload waited on the held {what}"));
}
/// A store of `grok-held`, whose cache file is then held for the next read.
#[cfg(unix)]
fn held_stored_catalog() -> (CatalogRace, HeldCacheFile) {
    let race = CatalogRace::new();
    let ModelsPrefetch::Fetched(write) = race.fetched(&["grok-held"]) else {
        unreachable!("a fresh fetch");
    };
    assert_eq!(write.store(), Persisted::Written);
    let bytes = std::fs::read(&race.cache.path).unwrap();
    std::fs::remove_file(&race.cache.path).unwrap();
    let file = HeldCacheFile::new(&race.cache, bytes);
    (race, file)
}
/// A cache write the home volume holds up holds up only other cache writes: its rows serve at once, a config reload
/// lands while it waits, and so do a fetch sent after it; once the write ends, disk and memory hold the rows sent last.
/// A held disk-cache reload holds up no config reload either: its rows land under the reloaded config, and not at all
/// when the reload moved the list to another endpoint.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
#[serial]
async fn a_held_cache_file_holds_up_no_config_reload() {
    let race = CatalogRace::new();
    let held = race.fetched(&["grok-held"]);
    let newer = race.fetched(&["grok-newer"]);
    let mut file = HeldCacheFile::new(&race.cache, Vec::new());
    let (gate, retry) = race.begin(true, held).await;
    gate.notify_one();
    file.reached().await;
    assert_eq!(
        race.memory(),
        catalog(&["grok-held"]),
        "the rows serve while their write waits"
    );
    reload_config_while_held(&race.mgr, RENAME_HELD, "cache write").await;
    assert_eq!(
        race.mgr.models()["grok-held"].info.name.as_deref(),
        Some("Reloaded")
    );
    let newer = race.begin(false, newer).await;
    newer.0.notify_one();
    for _ in 0..500 {
        if race.memory() == catalog(&["grok-newer"]) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        race.memory(),
        catalog(&["grok-newer"]),
        "a fetch sent later serves while the older write waits"
    );
    file.release();
    retry.expect("the retry").await.unwrap();
    race.land(newer).await;
    assert_eq!(race.disk(), catalog(&["grok-newer"]));
    assert_eq!(race.memory(), race.disk());

    for (toml, rows) in [
        (RENAME_HELD, catalog(&["grok-held"])),
        (
            r#"
                [endpoints]
                models_list_url = "http://127.0.0.1:9/v1/models"
            "#,
            None,
        ),
    ] {
        let (race, mut file) = held_stored_catalog();
        let reload = tokio::spawn({
            let mgr = race.mgr.clone();
            async move { mgr.reload_from_disk_cache().await }
        });
        file.reached().await;
        reload_config_while_held(&race.mgr, toml, "cache read").await;
        file.release();
        reload.await.unwrap();
        assert_eq!(race.memory(), rows, "{toml}");
        if rows.is_some() {
            assert_eq!(
                race.mgr.models()["grok-held"].info.name.as_deref(),
                Some("Reloaded"),
                "the reloaded rows resolve against the reloaded config"
            );
        }
    }
}
#[test]
fn first_apply_refresh_reselects_default_model() {
    let mgr = test_manager();
    let mut cfg = config::Config::default();
    cfg.models.default = Some("grok-3".to_string());
    assert!(!mgr.has_fetched_real_catalog());
    let prefetched = make_prefetched(&["grok-3", "grok-4"]);
    mgr.apply_refresh_result(&cfg, Some(prefetched), None);
    assert!(mgr.has_fetched_real_catalog());
    assert_eq!(mgr.current_model_id().0.as_ref(), "grok-3");
}
#[test]
fn subsequent_apply_refresh_preserves_user_model() {
    let mgr = test_manager();
    let mut cfg = config::Config::default();
    cfg.models.default = Some("grok-3".to_string());
    let prefetched = make_prefetched(&["grok-3", "grok-4"]);
    mgr.apply_refresh_result(&cfg, Some(prefetched), None);
    mgr.set_current_model_id(acp::ModelId::new("grok-4"));
    mgr.inner.catalog.write().prefetched = None;
    mgr.inner.catalog.write().etag = None;
    let prefetched = make_prefetched(&["grok-3", "grok-4"]);
    mgr.apply_refresh_result(&cfg, Some(prefetched), None);
    assert_eq!(
        mgr.current_model_id().0.as_ref(),
        "grok-4",
        "user's model selection must survive auth-change refresh"
    );
}
#[test]
fn subsequent_refresh_reselects_when_model_removed() {
    let mgr = test_manager();
    let mut cfg = config::Config::default();
    cfg.models.default = Some("grok-3".to_string());
    let prefetched = make_prefetched(&["grok-3", "grok-4"]);
    mgr.apply_refresh_result(&cfg, Some(prefetched), None);
    mgr.set_current_model_id(acp::ModelId::new("grok-4"));
    let prefetched = make_prefetched(&["grok-3", "grok-4.5"]);
    mgr.apply_refresh_result(&cfg, Some(prefetched), None);
    assert_eq!(
        mgr.current_model_id().0.as_ref(),
        "grok-3",
        "should fall back to config default when current is removed"
    );
}
#[tokio::test]
async fn apply_config_honors_new_preferred_model() {
    let mgr = test_manager();
    let mut cfg = config::Config::default();
    cfg.models.default = Some("grok-3".to_string());
    let prefetched = make_prefetched(&["grok-3", "grok-4"]);
    mgr.apply_refresh_result(&cfg, Some(prefetched), None);
    mgr.set_current_model_id(acp::ModelId::new("grok-4"));
    let mut stale_cfg = config::Config::default();
    stale_cfg.models.default = None;
    *mgr.inner.cfg.write() = stale_cfg;
    let mut new_cfg = config::Config::default();
    new_cfg.models.default = Some("grok-3".to_string());
    mgr.apply_config(new_cfg).await;
    assert_eq!(
        mgr.current_model_id().0.as_ref(),
        "grok-3",
        "apply_config must honor updated preferred model from config"
    );
}
#[tokio::test]
async fn apply_config_preserves_current_when_preferred_unchanged() {
    let mgr = test_manager();
    let cfg = config::Config::default();
    let prefetched = make_prefetched(&["grok-3", "grok-4"]);
    mgr.apply_refresh_result(&cfg, Some(prefetched), None);
    mgr.set_current_model_id(acp::ModelId::new("grok-4"));
    let new_cfg = config::Config::default();
    mgr.apply_config(new_cfg).await;
    assert_eq!(
        mgr.current_model_id().0.as_ref(),
        "grok-4",
        "apply_config must not reset model when preferred hasn't changed"
    );
}
#[tokio::test]
async fn apply_config_falls_back_when_preferred_not_in_catalog() {
    let mgr = test_manager();
    let mut cfg = config::Config::default();
    cfg.models.default = Some("grok-3".to_string());
    let prefetched = make_prefetched(&["grok-3", "grok-4"]);
    mgr.apply_refresh_result(&cfg, Some(prefetched), None);
    mgr.set_current_model_id(acp::ModelId::new("grok-4"));
    let mut new_cfg = config::Config::default();
    new_cfg.models.default = Some("grok-nonexistent".to_string());
    mgr.apply_config(new_cfg).await;
    let current = mgr.current_model_id();
    let first_available = mgr.available().keys().next().unwrap().clone();
    assert_eq!(
        current.0.as_ref(),
        first_available.0.as_ref(),
        "should fall back to first visible model when preferred not in catalog"
    );
}
#[tokio::test]
async fn apply_config_both_none_preferred_preserves_current() {
    let mgr = test_manager();
    let cfg = config::Config::default();
    let prefetched = make_prefetched(&["grok-3", "grok-4"]);
    mgr.apply_refresh_result(&cfg, Some(prefetched), None);
    mgr.set_current_model_id(acp::ModelId::new("grok-4"));
    let new_cfg = config::Config::default();
    mgr.apply_config(new_cfg).await;
    assert_eq!(
        mgr.current_model_id().0.as_ref(),
        "grok-4",
        "both-None preferred must preserve user's runtime model"
    );
}
#[tokio::test]
async fn apply_config_old_some_new_none_preserves_current() {
    let mgr = test_manager();
    let mut cfg = config::Config::default();
    cfg.models.default = Some("grok-3".to_string());
    let prefetched = make_prefetched(&["grok-3", "grok-4"]);
    mgr.apply_refresh_result(&cfg, Some(prefetched), None);
    assert_eq!(mgr.current_model_id().0.as_ref(), "grok-3");
    mgr.set_current_model_id(acp::ModelId::new("grok-4"));
    let new_cfg = config::Config::default();
    mgr.apply_config(new_cfg).await;
    assert_eq!(
        mgr.current_model_id().0.as_ref(),
        "grok-4",
        "old=Some new=None must not reset model (is_some guard)"
    );
}
#[tokio::test]
async fn auth_refresh_then_config_reload_preserves_user_model() {
    let mgr = test_manager();
    let mut cfg = config::Config::default();
    cfg.models.default = Some("grok-3".to_string());
    let prefetched = make_prefetched(&["grok-3", "grok-4"]);
    mgr.apply_refresh_result(&cfg, Some(prefetched), None);
    mgr.set_current_model_id(acp::ModelId::new("grok-4"));
    mgr.inner.catalog.write().prefetched = None;
    mgr.inner.catalog.write().etag = None;
    let prefetched = make_prefetched(&["grok-3", "grok-4"]);
    mgr.apply_refresh_result(&cfg, Some(prefetched), None);
    assert_eq!(mgr.current_model_id().0.as_ref(), "grok-4");
    let mut new_cfg = config::Config::default();
    new_cfg.models.default = Some("grok-4".to_string());
    mgr.apply_config(new_cfg).await;
    assert_eq!(mgr.current_model_id().0.as_ref(), "grok-4");
}
fn test_cache_manager(dir: &std::path::Path) -> ModelsCacheManager {
    ModelsCacheManager::at(dir.join(MODELS_CACHE_FILE), CACHE_TTL)
}
#[test]
#[serial]
fn reload_from_disk_cache_applies_external_catalog() {
    let mgr = test_manager();
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    cache.persist(
        &make_prefetched(&["grok-4.5", "grok-4.3"]),
        Some("etag-ext"),
        &mgr.cache_scope(),
        FetchStamp::sent_at(Utc::now()),
    );
    reload_from(&mgr, &cache);
    assert!(mgr.has_fetched_real_catalog());
    assert!(mgr.models().contains_key("grok-4.5"));
    assert!(mgr.models().contains_key("grok-4.3"));
    assert_eq!(mgr.inner.catalog.read().etag.as_deref(), Some("etag-ext"));
}
#[test]
#[serial]
fn reload_from_disk_cache_recomputes_allowlist_excludes_all() {
    let mgr = test_manager();
    let cfg = config_from_toml("[models]\nallowed_models = [\"keep-*\"]");
    mgr.apply_refresh_result(&cfg, Some(make_prefetched(&["other-1"])), None);
    assert!(
        mgr.allowlist_excludes_all(),
        "setup: allowlist should exclude the entire catalog"
    );
    *mgr.inner.cfg.write() = cfg.clone();
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    cache.persist(
        &make_prefetched(&["keep-1"]),
        Some("etag-keep"),
        &mgr.cache_scope(),
        FetchStamp::sent_at(Utc::now()),
    );
    reload_from(&mgr, &cache);
    assert!(mgr.models().contains_key("keep-1"));
    assert!(
        !mgr.allowlist_excludes_all(),
        "corrective external cache write must unlatch the prompt block"
    );
}
#[test]
#[serial]
fn reload_from_disk_cache_resolves_default_on_first_catalog() {
    let mgr = test_manager();
    assert!(!mgr.has_fetched_real_catalog());
    let cfg = config_from_toml("[models]\ndefault = \"keep-1\"");
    *mgr.inner.cfg.write() = cfg.clone();
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    cache.persist(
        &make_prefetched(&["keep-1", "other-1"]),
        Some("etag-first"),
        &mgr.cache_scope(),
        FetchStamp::sent_at(Utc::now()),
    );
    reload_from(&mgr, &cache);
    assert!(mgr.has_fetched_real_catalog());
    assert_eq!(
        mgr.current_model_id().0.as_ref(),
        "keep-1",
        "first real catalog must resolve the configured default"
    );
}
#[test]
#[serial]
fn reload_from_disk_cache_skips_identical_catalog_and_adopts_etag() {
    let mgr = test_manager();
    let cfg = config::Config::default();
    let prefetched = make_prefetched(&["grok-3", "grok-4"]);
    mgr.apply_refresh_result(&cfg, Some(prefetched.clone()), Some("etag-a".into()));
    mgr.set_current_model_id(acp::ModelId::new("grok-4"));
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    cache.persist(
        &prefetched,
        Some("etag-b"),
        &mgr.cache_scope(),
        FetchStamp::sent_at(Utc::now()),
    );
    reload_from(&mgr, &cache);
    assert_eq!(
        mgr.current_model_id().0.as_ref(),
        "grok-4",
        "identical catalog must not disturb the user's model"
    );
    assert_eq!(
        mgr.inner.catalog.read().etag.as_deref(),
        Some("etag-b"),
        "etag should be adopted so refresh_if_new_etag stays accurate"
    );
}
#[test]
#[serial]
fn reload_from_disk_cache_ignores_stale_cache() {
    let mgr = test_manager();
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    let scope = mgr.cache_scope();
    let stale = ModelsCache {
        fetched_at: Utc::now() - ChronoDuration::seconds(3600),
        renewed_at: None,
        grok_version: Some(xai_grok_version::VERSION.to_string()),
        auth_method: Some(scope.auth_method.clone()),
        origin: Some(scope.origin.clone()),
        identity: Some(scope.identity.clone()),
        etag: Some("etag-stale".into()),
        fetch_order: None,
        models: make_prefetched(&["grok-stale"]),
    };
    std::fs::write(&cache.path, serde_json::to_vec_pretty(&stale).unwrap()).unwrap();
    reload_from(&mgr, &cache);
    assert!(!mgr.models().contains_key("grok-stale"));
    assert!(mgr.inner.catalog.read().etag.is_none());
}
#[tokio::test]
async fn renew_ttl_does_not_shadow_a_newer_content_write() {
    let mgr = test_manager();
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    let scope = mgr.cache_scope();
    let a_fetched = FetchStamp::sent_at(Utc::now() - ChronoDuration::seconds(60));
    cache.persist(
        &make_prefetched(&["grok-a"]),
        Some("etag-a"),
        &scope,
        a_fetched,
    );
    assert!(cache.renew_ttl(&scope, a_fetched).await);
    let b_fetched = Utc::now() - ChronoDuration::seconds(30);
    cache.persist(
        &make_prefetched(&["grok-b"]),
        Some("etag-b"),
        &scope,
        FetchStamp::sent_at(b_fetched),
    );
    let loaded = cache
        .load_fresh(&scope)
        .expect("cache is fresh after renewal");
    assert!(
        loaded.models.contains_key("grok-b"),
        "a TTL renewal must not block a newer-content write"
    );
}
#[test]
#[serial]
fn reload_from_disk_cache_ignores_auth_method_mismatch() {
    let mgr = test_manager();
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    let scope = mgr.cache_scope();
    let other_auth = if scope.auth_method == CacheAuthMethod::Session {
        CacheAuthMethod::ApiKey
    } else {
        CacheAuthMethod::Session
    };
    let other = ModelsCacheScope {
        auth_method: other_auth,
        ..scope
    };
    cache.persist(
        &make_prefetched(&["grok-other-auth"]),
        Some("etag-x"),
        &other,
        FetchStamp::sent_at(Utc::now()),
    );
    reload_from(&mgr, &cache);
    assert!(!mgr.models().contains_key("grok-other-auth"));
}
#[test]
#[serial]
fn reload_from_disk_cache_ignores_origin_mismatch() {
    let mgr = test_manager();
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    let other = ModelsCacheScope {
        origin: "http://127.0.0.1:49953/v1/models".to_string(),
        ..mgr.cache_scope()
    };
    cache.persist(
        &make_prefetched(&["grok-other-origin"]),
        Some("etag-y"),
        &other,
        FetchStamp::sent_at(Utc::now()),
    );
    reload_from(&mgr, &cache);
    assert!(!mgr.models().contains_key("grok-other-origin"));
    assert!(mgr.inner.catalog.read().etag.is_none());
}
#[test]
fn models_persist_does_not_regress_to_an_older_fetch() {
    let mgr = test_manager();
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    let scope = mgr.cache_scope();
    let older = FetchStamp::sent_at(Utc::now() - ChronoDuration::seconds(90));
    let newer = FetchStamp::sent_at(Utc::now() - ChronoDuration::seconds(30));
    cache.persist(
        &make_prefetched(&["grok-new"]),
        Some("etag-new"),
        &scope,
        newer,
    );
    cache.persist(
        &make_prefetched(&["grok-old"]),
        Some("etag-old"),
        &scope,
        older,
    );
    let got = cache.load_fresh(&scope).unwrap();
    assert!(got.models.contains_key("grok-new"));
    assert_eq!(got.etag.as_deref(), Some("etag-new"));
}
#[test]
fn models_cache_read_is_scoped_by_identity() {
    let mgr = test_manager();
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    let base = mgr.cache_scope();
    let scope_a = ModelsCacheScope {
        identity: "identity-a".to_string(),
        ..base.clone()
    };
    let scope_b = ModelsCacheScope {
        identity: "identity-b".to_string(),
        ..base
    };
    cache.persist(
        &make_prefetched(&["grok-a"]),
        Some("etag-a"),
        &scope_a,
        FetchStamp::sent_at(Utc::now()),
    );
    assert!(
        cache.load_fresh(&scope_b).is_none(),
        "a different account must not read another account's cached catalog",
    );
    assert!(
        cache
            .load_fresh(&scope_a)
            .is_some_and(|hit| hit.models.contains_key("grok-a")),
        "the writing account still hits its own entry",
    );
}
#[test]
fn models_cache_read_is_scoped_by_alpha_test_key() {
    let mgr = test_manager();
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    let auth = GrokAuth::test_default();
    let base = mgr.cache_scope();
    let scope_a = ModelsCacheScope {
        identity: crate::agent::remote_config::settings_cache_identity(&auth, Some("alpha-a")),
        ..base.clone()
    };
    let scope_b = ModelsCacheScope {
        identity: crate::agent::remote_config::settings_cache_identity(&auth, Some("alpha-b")),
        ..base
    };
    cache.persist(
        &make_prefetched(&["grok-a"]),
        Some("etag-a"),
        &scope_a,
        FetchStamp::sent_at(Utc::now()),
    );
    assert!(
        cache.load_fresh(&scope_b).is_none(),
        "a different alpha cohort must not read another cohort's cached catalog",
    );
    assert!(
        cache
            .load_fresh(&scope_a)
            .is_some_and(|hit| hit.models.contains_key("grok-a")),
        "the same account and alpha still hits its own entry",
    );
}
#[test]
#[serial]
fn api_key_scope_identity_differs_per_key() {
    let _no_legacy = EnvGuard::unset("GROK_CODE_XAI_API_KEY");
    let endpoints = config::EndpointsConfig::default();
    let identity_for = |key: &str| {
        let _key = EnvGuard::set("XAI_API_KEY", key);
        resolve_models_cache_scope(&endpoints, ModelFetchAuth::ApiKey, None).identity
    };
    assert_eq!(
        identity_for("key-a"),
        identity_for("key-a"),
        "the same API key must resolve to one scope",
    );
    assert_ne!(
        identity_for("key-a"),
        identity_for("key-b"),
        "different API keys must not cross-read one cache entry",
    );
}
#[test]
#[serial]
fn custom_endpoint_scope_identity_differs_per_key() {
    let _no_legacy = EnvGuard::unset("GROK_CODE_XAI_API_KEY");
    let endpoints = config::EndpointsConfig::default();
    let identity_for = |key: &str| {
        let _key = EnvGuard::set("XAI_API_KEY", key);
        resolve_models_cache_scope(&endpoints, ModelFetchAuth::CustomEndpoint, None).identity
    };
    assert_eq!(
        identity_for("key-a"),
        identity_for("key-a"),
        "the same custom-endpoint key must resolve to one scope",
    );
    assert_ne!(
        identity_for("key-a"),
        identity_for("key-b"),
        "different keys on one custom endpoint must not cross-read",
    );
}
#[test]
#[serial]
fn custom_endpoint_scope_ignores_session_identity() {
    let _no_key = EnvGuard::unset("XAI_API_KEY");
    let _no_legacy = EnvGuard::unset("GROK_CODE_XAI_API_KEY");
    let endpoints = config::EndpointsConfig::default();
    let auth = GrokAuth {
        user_id: "account-a".to_string(),
        key: "token-1".to_string(),
        ..GrokAuth::test_default()
    };
    let with_session =
        resolve_models_cache_scope(&endpoints, ModelFetchAuth::CustomEndpoint, Some(&auth))
            .identity;
    let without_session =
        resolve_models_cache_scope(&endpoints, ModelFetchAuth::CustomEndpoint, None).identity;
    assert_eq!(
        with_session, without_session,
        "the session identity must not scope a custom-endpoint cache",
    );
}
#[test]
#[serial]
fn custom_endpoint_scope_keys_on_the_third_party_provider_login() {
    let _no_key = EnvGuard::unset("XAI_API_KEY");
    let _no_legacy = EnvGuard::unset("GROK_CODE_XAI_API_KEY");
    let endpoints = config::EndpointsConfig::default();
    let identity_for = |auth: Option<&GrokAuth>| {
        resolve_models_cache_scope(&endpoints, ModelFetchAuth::CustomEndpoint, auth).identity
    };
    let provider_login = |key: &str| GrokAuth {
        key: key.to_owned(),
        user_id: String::new(),
        auth_mode: xai_grok_login::AuthMode::External,
        ..GrokAuth::test_default()
    };
    let login_a = identity_for(Some(&provider_login("provider-token-a")));
    assert_ne!(identity_for(None), login_a);
    assert_ne!(
        identity_for(Some(&provider_login("provider-token-b"))),
        login_a
    );
}
#[test]
fn models_commit_gate_detects_account_switch() {
    let scope_for = |user_id: &str| ModelsCacheScope {
        auth_method: CacheAuthMethod::Session,
        origin: "https://origin.example/v1/models".to_string(),
        identity: crate::agent::remote_config::settings_cache_identity(
            &GrokAuth {
                user_id: user_id.to_string(),
                ..GrokAuth::test_default()
            },
            None,
        ),
    };
    let expected = scope_for("account-a");
    assert!(
        matches!(
            evaluate_models_commit(&expected, &scope_for("account-a"), true),
            Commit::CacheAndServe
        ),
        "the same account (token rotation) must still cache",
    );
    assert!(
        matches!(
            evaluate_models_commit(&expected, &scope_for("account-b"), true),
            Commit::ServeInMemory
        ),
        "a mid-fetch account switch must serve in memory, not cache under the old account",
    );
    let moved = ModelsCacheScope {
        origin: "https://other.example/v1/models".to_string(),
        ..expected.clone()
    };
    assert!(matches!(
        evaluate_models_commit(&expected, &moved, true),
        Commit::Abandon
    ));
}
#[test]
#[serial]
fn resolve_live_keeps_fetch_origin_when_disk_auth_absent() {
    let _no_legacy = EnvGuard::unset("GROK_CODE_XAI_API_KEY");
    let _key = EnvGuard::set("XAI_API_KEY", "boot-window-key");
    let session_auth = GrokAuth {
        user_id: "session-user".to_string(),
        ..GrokAuth::test_default()
    };
    let endpoints = resolve_startup_endpoints();
    let expected =
        resolve_models_cache_scope(&endpoints, ModelFetchAuth::Session, Some(&session_auth));
    let live = resolve_live_models_cache_scope(ModelFetchAuth::Session, None);
    assert_eq!(
        live.origin, expected.origin,
        "the live mode must not flip to the api-key origin",
    );
    assert!(
        matches!(
            evaluate_models_commit(&expected, &live, true),
            Commit::ServeInMemory
        ),
        "a disk-absent Session commit must serve in memory, not abandon the catalog",
    );
}
#[test]
#[serial]
fn reload_from_disk_cache_ignores_legacy_cache_without_origin() {
    let mgr = test_manager();
    let tmp = tempfile::TempDir::new().unwrap();
    let cache = test_cache_manager(tmp.path());
    let scope = mgr.cache_scope();
    let legacy = ModelsCache {
        fetched_at: Utc::now(),
        renewed_at: None,
        grok_version: Some(xai_grok_version::VERSION.to_string()),
        auth_method: Some(scope.auth_method.clone()),
        origin: None,
        identity: Some(scope.identity.clone()),
        etag: Some("etag-legacy".into()),
        fetch_order: None,
        models: make_prefetched(&["grok-legacy"]),
    };
    std::fs::write(&cache.path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
    reload_from(&mgr, &cache);
    assert!(!mgr.models().contains_key("grok-legacy"));
}
#[tokio::test]
async fn campaign_only_flip_does_not_reselect_live_session() {
    let mgr = test_manager();
    let mut cfg = config::Config::default();
    cfg.models.default = Some("alpha".to_string());
    mgr.apply_refresh_result(&cfg, Some(make_prefetched(&["alpha", "beta"])), None);
    *mgr.inner.cfg.write() = cfg.clone();
    assert_eq!(mgr.current_model_id().0.as_ref(), "alpha");
    let mut new_cfg = config::Config::default();
    new_cfg.models.default = Some("beta".to_string());
    new_cfg.models.default_is_campaign_driven = true;
    mgr.apply_config(new_cfg).await;
    assert_eq!(
        mgr.current_model_id().0.as_ref(),
        "alpha",
        "campaign-only flip must not yank a still-selectable live session"
    );
    let mgr2 = test_manager();
    let mut cfg2 = config::Config::default();
    cfg2.models.default = Some("alpha".to_string());
    mgr2.apply_refresh_result(&cfg2, Some(make_prefetched(&["alpha", "beta"])), None);
    *mgr2.inner.cfg.write() = cfg2.clone();
    let mut new_cfg2 = config::Config::default();
    new_cfg2.models.default = Some("beta".to_string());
    mgr2.apply_config(new_cfg2).await;
    assert_eq!(
        mgr2.current_model_id().0.as_ref(),
        "beta",
        "a non-campaign preferred change must reselect"
    );
}
#[test]
fn unavailable_campaign_default_falls_back_to_config_default() {
    let catalog = make_prefetched(&["real-model", "other-model"]);
    let mut cfg = config::Config::default();
    cfg.models.default = Some("missing-model".to_string());
    cfg.models.default_is_campaign_driven = true;
    cfg.models.pre_campaign_default = Some("real-model".to_string());
    let (key, _, _) = resolve_default_model(&cfg, &catalog, true);
    assert_eq!(
        key, "real-model",
        "must fall back to the pre-campaign default"
    );
    let mut cfg2 = config::Config::default();
    cfg2.models.default = Some("missing-model".to_string());
    cfg2.models.default_is_campaign_driven = true;
    cfg2.models.pre_campaign_default = Some("also-missing".to_string());
    let (key2, _, _) = resolve_default_model(&cfg2, &catalog, true);
    assert_eq!(&key2, catalog.keys().next().unwrap());
    let mut cfg3 = config::Config::default();
    cfg3.models.default = Some("missing-model".to_string());
    cfg3.models.pre_campaign_default = Some("real-model".to_string());
    let (key3, _, _) = resolve_default_model(&cfg3, &catalog, true);
    assert_eq!(
        &key3,
        catalog.keys().next().unwrap(),
        "non-campaign catalog miss must not recover via campaign state"
    );
    let mut cfg4 = config::Config {
        default_model_override: Some("missing-cli-model".to_string()),
        ..Default::default()
    };
    cfg4.models.default = Some("campaign-model".to_string());
    cfg4.models.default_is_campaign_driven = true;
    cfg4.models.pre_campaign_default = Some("real-model".to_string());
    let (key4, _, _) = resolve_default_model(&cfg4, &catalog, true);
    assert_eq!(
        &key4,
        catalog.keys().next().unwrap(),
        "a CLI pref miss must not detour through pre_campaign_default"
    );
}
use serial_test::serial;
use xai_grok_test_support::EnvGuard;
#[test]
#[serial]
fn resolve_custom_endpoint_always_wins() {
    let _key = EnvGuard::set("XAI_API_KEY", "test-key");
    let endpoints = config::EndpointsConfig {
        models_base_url: Some("https://custom.example.com".to_owned()),
        ..config::EndpointsConfig::default()
    };
    assert_eq!(
        ModelFetchAuth::resolve(&endpoints, true),
        ModelFetchAuth::CustomEndpoint,
    );
    assert_eq!(
        ModelFetchAuth::resolve(&endpoints, false),
        ModelFetchAuth::CustomEndpoint,
    );
}
#[test]
#[serial]
fn resolve_cached_session_wins_over_api_key() {
    let _key = EnvGuard::set("XAI_API_KEY", "test-key");
    let endpoints = config::EndpointsConfig::default();
    assert_eq!(
        ModelFetchAuth::resolve(&endpoints, true),
        ModelFetchAuth::Session,
        "cached session should take priority over API key",
    );
}
#[test]
#[serial]
fn resolve_api_key_used_when_no_session() {
    let _key = EnvGuard::set("XAI_API_KEY", "test-key");
    let endpoints = config::EndpointsConfig::default();
    assert_eq!(
        ModelFetchAuth::resolve(&endpoints, false),
        ModelFetchAuth::ApiKey,
        "API key should be used when no cached session exists",
    );
}
#[test]
#[serial]
fn resolve_falls_back_to_api_key_when_nothing_set_in_mlx_build() {
    let _unset = EnvGuard::unset("XAI_API_KEY");
    let _unset_legacy = EnvGuard::unset("GROK_CODE_XAI_API_KEY");
    let endpoints = config::EndpointsConfig::default();
    assert_eq!(
        ModelFetchAuth::resolve(&endpoints, false),
        ModelFetchAuth::ApiKey,
        "MLX build / local endpoint should fall back to ApiKey so /v1/models loads without OAuth",
    );
}
#[test]
#[serial]
fn resolve_deployment_key_when_no_session_or_api_key() {
    let _unset = EnvGuard::unset("XAI_API_KEY");
    let _unset_legacy = EnvGuard::unset("GROK_CODE_XAI_API_KEY");
    let endpoints = config::EndpointsConfig {
        deployment_key: Some("deploy-key".to_owned()),
        ..config::EndpointsConfig::default()
    };
    assert_eq!(
        ModelFetchAuth::resolve(&endpoints, false),
        ModelFetchAuth::Deployment,
    );
}
#[test]
#[serial]
fn resolve_deployment_key_outranks_ambient_api_key() {
    let _key = EnvGuard::set("XAI_API_KEY", "stray-env-key");
    let endpoints = config::EndpointsConfig {
        deployment_key: Some("deploy-key".to_owned()),
        ..config::EndpointsConfig::default()
    };
    assert_eq!(
        ModelFetchAuth::resolve(&endpoints, false),
        ModelFetchAuth::Deployment,
        "managed deployment_key should outrank an ambient XAI_API_KEY",
    );
    assert_eq!(
        ModelFetchAuth::resolve(&endpoints, true),
        ModelFetchAuth::Session,
        "an active session should still win over a managed deployment",
    );
}
#[test]
#[serial]
fn prefetch_env_none_when_remote_fetch_disabled_despite_credentials() {
    let _key = EnvGuard::set("XAI_API_KEY", "stray-env-key");
    let endpoints = config::EndpointsConfig {
        deployment_key: Some("deploy-key".to_owned()),
        models_base_url: Some("https://custom.example.com".to_owned()),
        ..config::EndpointsConfig::default()
    };
    assert!(
        resolve_prefetch_inputs_from_parts(
            Some(GrokAuth::test_default()),
            endpoints.clone(),
            false,
        )
        .is_none(),
        "session auth must not re-arm the prefetch when remote_fetch is off",
    );
    assert!(
        resolve_prefetch_inputs_from_parts(None, endpoints, false).is_none(),
        "API key / deployment key / custom endpoint must not re-arm it either",
    );
}
#[test]
#[serial]
fn prefetch_env_resolves_when_remote_fetch_enabled() {
    let _unset = EnvGuard::unset("XAI_API_KEY");
    let _unset_legacy = EnvGuard::unset("GROK_CODE_XAI_API_KEY");
    let endpoints = config::EndpointsConfig {
        deployment_key: Some("deploy-key".to_owned()),
        ..config::EndpointsConfig::default()
    };
    assert!(resolve_prefetch_inputs_from_parts(None, endpoints, true).is_some());
    let default_prefetch =
        resolve_prefetch_inputs_from_parts(None, config::EndpointsConfig::default(), true);
    assert_eq!(
        default_prefetch.map(|p| p.model_fetch_auth),
        Some(ModelFetchAuth::ApiKey),
        "MLX default local endpoint must resolve ApiKey prefetch even without XAI_API_KEY",
    );
}
#[test]
#[serial]
fn external_provider_login_and_non_xai_hosts_fetch_models_with_remote_fetch_off() {
    let home = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(
        home.path().join("config.toml"),
        "[features]\nremote_fetch = false\n",
    )
    .expect("write config.toml");
    let _home = EnvGuard::set("GROK_HOME", home.path().to_str().expect("utf-8 temp path"));
    let _no_key = EnvGuard::unset("XAI_API_KEY");
    let _no_legacy_key = EnvGuard::unset("GROK_CODE_XAI_API_KEY");
    let xai_endpoints = config::EndpointsConfig {
        models_base_url: Some("https://api.x.ai/v1".to_owned()),
        ..config::EndpointsConfig::default()
    };
    let provider_login = GrokAuth {
        auth_mode: xai_grok_login::AuthMode::External,
        ..GrokAuth::test_default()
    };
    assert!(!models_fetch_enabled(
        &xai_endpoints,
        Some(&GrokAuth::test_default())
    ));
    assert!(models_fetch_enabled(&xai_endpoints, Some(&provider_login)));
    let lan_endpoints = config::EndpointsConfig {
        models_base_url: Some("http://192.168.1.50:8080/v1".to_owned()),
        ..config::EndpointsConfig::default()
    };
    assert!(models_fetch_enabled(&lan_endpoints, None));
    assert!(models_fetch_enabled(
        &config::EndpointsConfig::default(),
        None
    ));
}
#[tokio::test]
async fn fetch_and_apply_degrades_offline_when_remote_fetch_disabled() {
    let mgr = test_manager();
    mgr.insert_test_entry("static-one", make_model_entry("static-one"));
    mgr.fetch_and_apply_inner(false).await;
    assert!(
        !mgr.has_fetched_real_catalog(),
        "no catalog fetch may be recorded when remote_fetch is disabled",
    );
    assert!(
        mgr.models().contains_key("static-one"),
        "the static catalog must keep resolving",
    );
}
#[test]
fn default_model_skips_oauth_only_for_api_key_users() {
    let cfg = config::Config::default();
    let mut catalog = IndexMap::new();
    let mut oauth_only = make_model_entry("oauth-only");
    oauth_only.info.supported_in_api = false;
    catalog.insert("oauth-only".to_string(), oauth_only);
    catalog.insert("public-model".to_string(), make_model_entry("public-model"));
    let (key, _, _) = resolve_default_model(&cfg, &catalog, false);
    assert_ne!(
        key, "oauth-only",
        "API-key default must not be an OAuth-only model"
    );
    assert_eq!(key, "public-model");
    let (key, _, _) = resolve_default_model(&cfg, &catalog, true);
    assert!(
        key == "oauth-only" || key == "public-model",
        "OAuth user should be able to use either model as default"
    );
}
#[test]
fn visible_for_auth_logic() {
    let mut info = config::ModelInfo::fallback("test");
    assert!(info.visible_for_auth(true));
    assert!(info.visible_for_auth(false));
    info.hidden = true;
    assert!(!info.visible_for_auth(true));
    assert!(!info.visible_for_auth(false));
    info.hidden = false;
    info.supported_in_api = false;
    assert!(info.visible_for_auth(true));
    assert!(!info.visible_for_auth(false));
}
fn make_entry_config(model: &str, name: Option<&str>) -> config::ModelEntryConfig {
    make_entry_config_with_id(None, model, name)
}
fn make_entry_config_with_id(
    id: Option<&str>,
    model: &str,
    name: Option<&str>,
) -> config::ModelEntryConfig {
    config::ModelEntryConfig {
        id: id.map(|s| s.to_owned()),
        model: model.to_owned(),
        base_url: "https://test.api/v1".to_owned(),
        name: name.map(|n| n.to_owned()),
        context_window: std::num::NonZeroU64::new(200_000).unwrap(),
        ..Default::default()
    }
}
#[test]
fn build_prefetched_map_distinct_ids_same_slug() {
    let entries = vec![
        make_entry_config_with_id(Some("auto"), "grok-build", Some("Auto")),
        make_entry_config_with_id(Some("grok-build"), "grok-build", Some("Grok Build")),
        make_entry_config_with_id(
            Some("experimental-fast"),
            "experimental-fast",
            Some("Grok Fast"),
        ),
    ];
    let map = build_prefetched_map(entries, None);
    assert_eq!(map.len(), 3, "all three entries should survive");
    assert!(map.contains_key("auto"));
    assert!(map.contains_key("grok-build"));
    assert!(map.contains_key("experimental-fast"));
    let Some(auto) = map.get("auto") else {
        panic!("expected auto: {map:?}");
    };
    assert_eq!(
        auto.info.model, "grok-build",
        "auto entry should still route to grok-build"
    );
    let Some(build) = map.get("grok-build") else {
        panic!("expected grok-build: {map:?}");
    };
    assert_eq!(build.info.model, "grok-build");
}
#[test]
fn build_prefetched_map_no_id_falls_back_to_slug() {
    let entries = vec![
        make_entry_config("model-a", Some("Model A")),
        make_entry_config("model-b", Some("Model B")),
    ];
    let map = build_prefetched_map(entries, None);
    assert_eq!(map.len(), 2);
    assert!(map.contains_key("model-a"));
    assert!(map.contains_key("model-b"));
}
#[test]
fn build_prefetched_map_duplicate_id_overwrites() {
    let entries = vec![
        make_entry_config_with_id(Some("grok-build"), "grok-build", Some("First")),
        make_entry_config_with_id(Some("grok-build"), "grok-build", Some("Second")),
    ];
    let map = build_prefetched_map(entries, None);
    assert_eq!(map.len(), 1, "duplicate id: second overwrites first");
    let Some(build) = map.get("grok-build") else {
        panic!("expected grok-build: {map:?}");
    };
    assert_eq!(build.info.name.as_deref(), Some("Second"));
}
#[test]
fn resolve_default_model_prefers_id_over_model_slug() {
    let mut catalog: IndexMap<String, ModelEntry> = IndexMap::new();
    catalog.insert(
        "auto-grok-build".to_string(),
        make_model_entry("grok-build"),
    );
    catalog.insert("grok-build".to_string(), make_model_entry("grok-build"));
    let mut cfg = config::Config::default();
    cfg.models.default = Some("grok-build".to_string());
    let (key, _, _) = resolve_default_model(&cfg, &catalog, true);
    assert_eq!(key, "grok-build", "must match id, not first slug hit");
}
#[test]
fn resolve_catalog_key_maps_routing_slug_to_config_key() {
    let mut models = IndexMap::new();
    models.insert(
        "enterprise-grok-build".to_string(),
        make_model_entry("grok-4.5"),
    );
    models.insert("grok-4.3".to_string(), make_model_entry("grok-4.3"));
    let persisted = acp::ModelId::new("grok-4.5");
    let key = resolve_catalog_key(&models, &persisted).expect("slug must resolve");
    assert_eq!(key.0.as_ref(), "enterprise-grok-build");
}
#[test]
fn resolve_catalog_key_prefers_exact_key_match() {
    let mut models = IndexMap::new();
    models.insert("grok-4.5".to_string(), make_model_entry("grok-4.5"));
    let persisted = acp::ModelId::new("grok-4.5");
    let key = resolve_catalog_key(&models, &persisted).expect("exact key must resolve");
    assert_eq!(key.0.as_ref(), "grok-4.5");
}
#[test]
fn resolve_catalog_key_last_slug_match_wins() {
    let mut models = IndexMap::new();
    models.insert(
        "default-grok-build".to_string(),
        make_model_entry("grok-4.5"),
    );
    models.insert("user-grok-build".to_string(), make_model_entry("grok-4.5"));
    let persisted = acp::ModelId::new("grok-4.5");
    let key = resolve_catalog_key(&models, &persisted).expect("slug must resolve");
    assert_eq!(key.0.as_ref(), "user-grok-build");
}
#[test]
fn selectable_catalog_key_for_persisted_none_when_resolved_not_available() {
    let mut models = IndexMap::new();
    models.insert(
        "enterprise-grok-build".to_string(),
        make_model_entry("grok-4.5"),
    );
    let available: IndexMap<_, _> = IndexMap::new();
    let persisted = acp::ModelId::new("grok-4.5");
    assert!(selectable_catalog_key_for_persisted(&models, &available, &persisted).is_none());
}
#[test]
fn selectable_prefers_available_identity_over_non_selectable_exact_key() {
    let mut models = IndexMap::new();
    models.insert("grok-build".to_string(), make_model_entry("grok-build"));
    models.insert(
        "enterprise-grok-build".to_string(),
        make_model_entry("grok-build"),
    );
    models.insert("grok-4.3".to_string(), make_model_entry("grok-4.3"));
    let available = test_available_keys(&["enterprise-grok-build", "grok-4.3"]);
    let persisted = acp::ModelId::new("grok-build");
    assert_eq!(
        resolve_catalog_key(&models, &persisted)
            .expect("exact key exists")
            .0
            .as_ref(),
        "grok-build"
    );
    let key = selectable_catalog_key_for_persisted(&models, &available, &persisted)
        .expect("must resolve to selectable section");
    assert_eq!(key.0.as_ref(), "enterprise-grok-build");
}
#[test]
fn selectable_matches_routing_slug_when_no_exact_key() {
    let mut models = IndexMap::new();
    models.insert(
        "enterprise-grok-build".to_string(),
        make_model_entry("grok-build"),
    );
    models.insert("grok-4.3".to_string(), make_model_entry("grok-4.3"));
    let available = test_available_keys(&["enterprise-grok-build", "grok-4.3"]);
    let persisted = acp::ModelId::new("grok-build");
    let key = selectable_catalog_key_for_persisted(&models, &available, &persisted)
        .expect("slug must resolve to selectable key");
    assert_eq!(key.0.as_ref(), "enterprise-grok-build");
}
#[test]
fn selectable_prefers_exact_key_over_later_slug_match() {
    let mut models = IndexMap::new();
    models.insert("grok-build".to_string(), make_model_entry("grok-4.5"));
    models.insert("other".to_string(), make_model_entry("grok-build"));
    let available = test_available_keys(&["grok-build", "other"]);
    let persisted = acp::ModelId::new("grok-build");
    let key = selectable_catalog_key_for_persisted(&models, &available, &persisted)
        .expect("exact selectable key must win");
    assert_eq!(key.0.as_ref(), "grok-build");
}
fn test_available_keys(keys: &[&str]) -> IndexMap<acp::ModelId, acp::ModelInfo> {
    keys.iter()
        .map(|k| {
            let id = acp::ModelId::new(*k);
            (id.clone(), acp::ModelInfo::new(id, (*k).to_string()))
        })
        .collect()
}
#[tokio::test(start_paused = true)]
async fn bounded_auth_refresh_times_out_to_none() {
    let started = tokio::time::Instant::now();
    let result =
        ModelsManager::bounded_auth_refresh(std::future::pending::<Option<GrokAuth>>()).await;
    assert!(result.is_none(), "a hung auth refresh must yield None");
    assert!(
        started.elapsed() >= crate::http::STARTUP_AUTH_REFRESH_TIMEOUT,
        "must wait the full bound before giving up",
    );
}
#[tokio::test]
async fn bounded_auth_refresh_passes_through_ready_value() {
    let result =
        ModelsManager::bounded_auth_refresh(async { Some(GrokAuth::test_default()) }).await;
    assert!(
        result.is_some(),
        "a ready session must pass through unchanged"
    );
}
#[tokio::test]
async fn explicit_model_pick_survives_first_real_catalog() {
    let mgr = test_manager();
    let cfg = config_from_toml("[models]\ndefault = \"grok-4.5\"");
    mgr.set_current_model_id(acp::ModelId::new("grok-4"));
    mgr.apply_refresh_result(&cfg, Some(make_prefetched(&["grok-4.5", "grok-4"])), None);
    assert_eq!(
        mgr.current_model_id().0.as_ref(),
        "grok-4",
        "an explicit /model pick must survive the first real catalog",
    );
}
fn catalog_ids(catalog: &IndexMap<String, ModelEntry>) -> BTreeSet<&str> {
    catalog.keys().map(String::as_str).collect()
}
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn empty_models_reply_is_a_failed_refresh_that_keeps_the_last_list() {
    use xai_grok_test_support::MockInferenceServer;
    let _no_key = EnvGuard::unset("XAI_API_KEY");
    let _no_legacy_key = EnvGuard::unset("GROK_CODE_XAI_API_KEY");
    let server = MockInferenceServer::start_with_models(vec![])
        .await
        .expect("mock models endpoint starts");
    let cfg = config_from_toml(&format!(
        "[endpoints]\nmodels_base_url = \"{}\"\n",
        server.url()
    ));
    let mgr = cold_manager(cfg.clone(), Arc::new(FailingEndpoint));
    assert!(mgr.apply_refresh_result(&cfg, Some(make_prefetched(&["proxy-a"])), None));
    let endpoints = cfg.endpoints.clone();
    let auth = GrokAuth {
        key: "external-provider-token".to_owned(),
        auth_mode: xai_grok_login::AuthMode::External,
        ..GrokAuth::default()
    };
    let reply = tokio::task::spawn_blocking(move || {
        match super::super::fetch_models_uncommitted(
            &endpoints,
            Some(&auth),
            ModelFetchAuth::CustomEndpoint,
            true,
        ) {
            super::super::ModelsPrefetch::Unavailable => None,
            super::super::ModelsPrefetch::Cached(cached) => Some(cached.models),
            super::super::ModelsPrefetch::Fetched(write) => Some(write.into_models()),
        }
    })
    .await
    .expect("fetch task joins");
    let applied = mgr.apply_refresh_result(&cfg, reply, None);
    assert_eq!(1, server.request_count_for("/v1/models"));
    assert!(!applied);
    assert_eq!(BTreeSet::from(["proxy-a"]), catalog_ids(&mgr.models()));
}
