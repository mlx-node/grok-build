use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::Commit;
use super::cache::{CacheResult, FetchStamp, ModelsCacheManager};
use super::validation::{ModelsCacheScope, evaluate_models_commit};

pub(crate) enum ModelsPrefetch<E> {
    Cached(CacheResult<E>),
    Fetched(ModelsCacheWrite<E>),
    Unavailable,
}

impl<E> ModelsPrefetch<E>
where
    E: Serialize + DeserializeOwned + Clone,
{
    fn commit(self) -> Option<IndexMap<String, E>> {
        match self {
            Self::Cached(cached) => Some(cached.models),
            Self::Fetched(write) => Some(write.commit()),
            Self::Unavailable => None,
        }
    }
}

pub(crate) struct ModelsCacheWrite<E> {
    models: IndexMap<String, E>,
    etag: Option<String>,
    scope: ModelsCacheScope,
    fetched: FetchStamp,
    cache: ModelsCacheManager<E>,
}

impl<E> ModelsCacheWrite<E> {
    pub(crate) fn fetched(&self) -> FetchStamp {
        self.fetched
    }

    /// The fetched catalog without persisting it.
    #[cfg(test)]
    pub(crate) fn into_models(self) -> IndexMap<String, E> {
        self.models
    }
}

impl<E> ModelsCacheWrite<E>
where
    E: Serialize + DeserializeOwned + Clone,
{
    fn commit(self) -> IndexMap<String, E> {
        self.cache.persist(
            &self.models,
            self.etag.as_deref(),
            &self.scope,
            self.fetched,
        );
        self.models
    }

    /// The rows, their ETag and their fetch time once written to the cache; `None`, with nothing written, when the
    /// cache holds a newer fetch.
    pub(crate) fn store(self) -> Option<CacheResult<E>> {
        self.cache
            .persist(
                &self.models,
                self.etag.as_deref(),
                &self.scope,
                self.fetched,
            )
            .then_some(CacheResult {
                models: self.models,
                etag: self.etag,
                fetched: self.fetched,
            })
    }
}

pub(crate) fn fetch_catalog<E>(
    cache: &ModelsCacheManager<E>,
    scope: &ModelsCacheScope,
    remote_fetch_enabled: bool,
    fetch: impl FnOnce() -> Option<(IndexMap<String, E>, Option<String>)>,
) -> ModelsPrefetch<E>
where
    E: Serialize + DeserializeOwned + Clone,
{
    fetch_catalog_with_clock(cache, scope, remote_fetch_enabled, Utc::now, fetch)
}

/// [`fetch_catalog`] reading the wall clock from `clock`.
fn fetch_catalog_with_clock<E>(
    cache: &ModelsCacheManager<E>,
    scope: &ModelsCacheScope,
    remote_fetch_enabled: bool,
    clock: impl FnOnce() -> DateTime<Utc>,
    fetch: impl FnOnce() -> Option<(IndexMap<String, E>, Option<String>)>,
) -> ModelsPrefetch<E>
where
    E: Serialize + DeserializeOwned + Clone,
{
    if let Some(cached) = cache.load_fresh(scope) {
        return ModelsPrefetch::Cached(cached);
    }

    if !remote_fetch_enabled {
        tracing::info!("models fetch skipped: remote_fetch disabled");
        return ModelsPrefetch::Unavailable;
    }

    let fetched = FetchStamp::sent_at(clock());
    match fetch() {
        Some((models, etag)) => ModelsPrefetch::Fetched(ModelsCacheWrite {
            models,
            etag,
            scope: scope.clone(),
            fetched,
            cache: cache.clone(),
        }),
        None => ModelsPrefetch::Unavailable,
    }
}

/// Persist without the policy/identity gate because the caller resolved auth synchronously before any session exists.
/// Catalog loads go through `commit_catalog_fetch`.
pub(crate) fn prefetch_catalog_blocking<E>(
    manager: &ModelsCacheManager<E>,
    scope: &ModelsCacheScope,
    remote_fetch_enabled: bool,
    fetch: impl FnOnce() -> Option<(IndexMap<String, E>, Option<String>)>,
) -> Option<IndexMap<String, E>>
where
    E: Serialize + DeserializeOwned + Clone,
{
    fetch_catalog(manager, scope, remote_fetch_enabled, fetch).commit()
}

/// Apply the commit gate. `live` runs only after a real fetch, so a cache hit does not re-read disk auth.
/// Its fetch policy is read after the fetch so a mid-fetch disable abandons the result.
pub(super) fn commit_catalog_fetch<E>(
    expected: &ModelsCacheScope,
    fetched: ModelsPrefetch<E>,
    live: impl FnOnce() -> (ModelsCacheScope, bool),
) -> Option<IndexMap<String, E>>
where
    E: Serialize + DeserializeOwned + Clone,
{
    match fetched {
        ModelsPrefetch::Cached(cached) => Some(cached.models),
        ModelsPrefetch::Fetched(write) => {
            let (live_scope, fetch_enabled) = live();
            apply_models_commit(
                evaluate_models_commit(expected, &live_scope, fetch_enabled),
                write,
            )
        }
        ModelsPrefetch::Unavailable => None,
    }
}

fn apply_models_commit<E>(
    decision: Commit,
    write: ModelsCacheWrite<E>,
) -> Option<IndexMap<String, E>>
where
    E: Serialize + DeserializeOwned + Clone,
{
    match decision {
        Commit::CacheAndServe => Some(write.commit()),
        Commit::ServeInMemory => {
            tracing::info!("models fetch served in memory; not cached until the session persists");
            Some(write.models)
        }
        #[cfg(test)]
        Commit::Retry => {
            tracing::info!("models load discarded fetch: policy repair pending");
            None
        }
        Commit::Abandon => {
            tracing::info!("models load discarded fetch: policy or origin changed");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::remote_config::catalog_cache::CacheAuthMethod;

    fn scope(origin: &str, identity: &str) -> ModelsCacheScope {
        ModelsCacheScope {
            auth_method: CacheAuthMethod::Session,
            origin: origin.to_string(),
            identity: identity.to_string(),
        }
    }

    fn fetched_write(
        cache: &ModelsCacheManager<String>,
        scope: &ModelsCacheScope,
    ) -> ModelsCacheWrite<String> {
        let mut models = IndexMap::new();
        models.insert("grok".to_string(), "model".to_string());
        match fetch_catalog(cache, scope, true, || Some((models, None))) {
            ModelsPrefetch::Fetched(write) => write,
            ModelsPrefetch::Cached(_) | ModelsPrefetch::Unavailable => {
                panic!("expected a fetched catalog")
            }
        }
    }

    /// A fetch sent while the clock ran an hour ahead, then a refetch once it stepped back: the refetch reads back at
    /// once, and a fetch sent before it never replaces it, whatever the clock said when each was sent.
    #[test]
    fn a_refetch_after_the_clock_steps_back_reads_back_at_once() {
        let hour_ahead = || Utc::now() + chrono::TimeDelta::hours(1);
        let scope = scope("https://origin.example/v1/models", "account-a");
        let fetched =
            |cache: &ModelsCacheManager<String>, clock: &dyn Fn() -> DateTime<Utc>, id: &str| {
                let rows = IndexMap::from([(id.to_string(), "model".to_string())]);
                match fetch_catalog_with_clock(cache, &scope, true, clock, || Some((rows, None))) {
                    ModelsPrefetch::Fetched(write) => write,
                    ModelsPrefetch::Cached(_) | ModelsPrefetch::Unavailable => {
                        panic!("expected a fetched catalog")
                    }
                }
            };
        let stored = |cache: &ModelsCacheManager<String>| {
            cache
                .load_fresh(&scope)
                .map(|read| read.models.into_keys().collect::<Vec<_>>())
        };

        let dir = tempfile::tempdir().unwrap();
        let cache = ModelsCacheManager::at(
            dir.path().join("models.json"),
            std::time::Duration::from_secs(300),
        );
        let _ = fetched(&cache, &hour_ahead, "grok-ahead").store();
        let _ = fetched(&cache, &Utc::now, "grok-after").store();
        assert_eq!(stored(&cache), Some(vec!["grok-after".to_string()]));

        let dir = tempfile::tempdir().unwrap();
        let cache = ModelsCacheManager::at(
            dir.path().join("models.json"),
            std::time::Duration::from_secs(300),
        );
        let sent_first = fetched(&cache, &hour_ahead, "grok-sent-first");
        let sent_last = fetched(&cache, &Utc::now, "grok-sent-last");
        let _ = sent_last.store();
        let _ = sent_first.store();
        assert_eq!(stored(&cache), Some(vec!["grok-sent-last".to_string()]));
    }

    #[test]
    fn commit_gate_writes_only_on_cache_and_serve() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ModelsCacheManager::at(
            dir.path().join("models.json"),
            std::time::Duration::from_secs(300),
        );
        let expected = scope("https://origin.example/v1/models", "account-a");
        let cases = [
            (Commit::Retry, false, false),
            (Commit::Abandon, false, false),
            (Commit::ServeInMemory, true, false),
            (Commit::CacheAndServe, true, true),
        ];
        for (decision, serves, writes) in cases {
            let _ = std::fs::remove_file(&cache.path);
            let write = fetched_write(&cache, &expected);
            let served = apply_models_commit(decision, write);
            assert_eq!(served.is_some(), serves);
            assert_eq!(cache.path.exists(), writes);
        }
    }
}
