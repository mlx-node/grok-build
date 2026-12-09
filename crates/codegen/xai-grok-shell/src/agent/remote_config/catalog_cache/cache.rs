use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::validation::{CacheAuthMethod, ModelsCacheScope};
use xai_grok_config::cache_file::{
    CacheFileMode, CacheLoadError, is_fresh, read_capped, write_atomic,
};

pub(crate) const MODELS_CACHE_FILE: &str = "models_cache.json";
pub(crate) const CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(300);
const MODELS_CACHE_MAX_BYTES: u64 = 4 << 20;

// One lock covers read, check, and write so an older fetch cannot win.
static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct ModelsCache<E> {
    pub(crate) fetched_at: DateTime<Utc>,

    /// A TTL renewal writes this field and leaves `fetched_at` unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) renewed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) grok_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) auth_method: Option<CacheAuthMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) origin: Option<String>,

    /// A legacy `None` misses and refetches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) fetch_order: Option<FetchOrder>,
    pub(crate) models: IndexMap<String, E>,
}

impl<E> ModelsCache<E> {
    fn stamp(&self) -> FetchStamp {
        FetchStamp {
            at: self.fetched_at,
            order: self.fetch_order,
        }
    }
}

pub(crate) struct CacheResult<E> {
    pub(crate) models: IndexMap<String, E>,
    pub(crate) etag: Option<String>,
    pub(crate) fetched: FetchStamp,
}

/// What a cache write did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Persisted {
    Written,
    /// The cache holds a fetch for the scope that this one does not replace; nothing was written.
    NewerOnDisk,
    /// The cache keeps what it held.
    IoFailed,
}

/// When a fetch was sent. `at` is the wall clock, which the TTL counts from; `order` places the fetch among those of
/// the process that sent it, which keep the order they were sent in when the clock steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FetchStamp {
    at: DateTime<Utc>,
    /// `None` on an entry an older build wrote.
    order: Option<FetchOrder>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FetchOrder {
    process: uuid::Uuid,
    seq: u64,
}

impl FetchStamp {
    /// A fetch sent at `at`, after every fetch this process stamped before.
    pub(crate) fn sent_at(at: DateTime<Utc>) -> Self {
        static PROCESS: std::sync::LazyLock<uuid::Uuid> =
            std::sync::LazyLock::new(uuid::Uuid::new_v4);
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self {
            at,
            order: Some(FetchOrder {
                process: *PROCESS,
                seq: SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            }),
        }
    }

    /// Whether rows of the fetch stamped `self` replace rows of the fetch stamped `held`. Of one process's fetches the
    /// one sent later does. Across processes the later wall clock does, the sequence breaking a tie, and a `held` time
    /// past the clock (it stepped back since) gives way.
    pub(crate) fn replaces(&self, held: &Self) -> bool {
        match (self.order, held.order) {
            (Some(new), Some(old)) if new.process == old.process => old.seq < new.seq,
            _ => held.at > Utc::now() || (held.at, held.seq()) < (self.at, self.seq()),
        }
    }

    fn seq(&self) -> u64 {
        self.order.map_or(0, |order| order.seq)
    }
}

#[derive(Clone)]
pub(crate) struct ModelsCacheManager<E> {
    pub(crate) path: std::path::PathBuf,
    pub(crate) ttl: std::time::Duration,
    entry: std::marker::PhantomData<E>,
}

impl<E> ModelsCacheManager<E> {
    pub(crate) fn at(path: std::path::PathBuf, ttl: std::time::Duration) -> Self {
        Self {
            path,
            ttl,
            entry: std::marker::PhantomData,
        }
    }

    pub(crate) fn new() -> Self {
        Self::default()
    }
}

impl<E> Default for ModelsCacheManager<E> {
    fn default() -> Self {
        Self::at(xai_dirs::grok_home().join(MODELS_CACHE_FILE), CACHE_TTL)
    }
}

impl<E> ModelsCacheManager<E>
where
    E: Serialize + DeserializeOwned + Clone,
{
    pub(crate) fn load_fresh(&self, scope: &ModelsCacheScope) -> Option<CacheResult<E>> {
        match self.try_load_fresh(scope) {
            Ok(hit) => Some(hit),
            Err(status) => {
                status.log(&self.path);
                None
            }
        }
    }

    fn try_load_fresh(&self, scope: &ModelsCacheScope) -> Result<CacheResult<E>, CacheLoadError> {
        let data =
            read_capped(&self.path, MODELS_CACHE_MAX_BYTES).ok_or(CacheLoadError::NotFound)?;
        let cache: ModelsCache<E> =
            serde_json::from_slice(&data).map_err(|_| CacheLoadError::ParseFailed)?;
        if cache.grok_version.as_deref() != Some(xai_grok_version::VERSION) {
            return Err(CacheLoadError::VersionMismatch);
        }
        if cache.auth_method.as_ref() != Some(&scope.auth_method) {
            return Err(CacheLoadError::ScopeMismatch("auth method"));
        }
        if cache.origin.as_deref() != Some(scope.origin.as_str()) {
            return Err(CacheLoadError::ScopeMismatch("origin"));
        }
        if cache.identity.as_deref() != Some(scope.identity.as_str()) {
            return Err(CacheLoadError::ScopeMismatch("identity"));
        }
        if !is_fresh(cache.renewed_at.unwrap_or(cache.fetched_at), self.ttl) {
            return Err(CacheLoadError::Stale);
        }
        tracing::debug!(count = cache.models.len(), "loaded models from disk cache");
        Ok(CacheResult {
            fetched: cache.stamp(),
            models: cache.models,
            etag: cache.etag,
        })
    }

    pub(crate) fn persist(
        &self,
        models: &IndexMap<String, E>,
        etag: Option<&str>,
        scope: &ModelsCacheScope,
        fetched: FetchStamp,
    ) -> Persisted {
        self.write_entry(models, etag, scope, fetched, false)
    }

    /// [`Self::persist`] for rows the endpoint confirmed just now: the entry is renewed as it is written, so it reads
    /// fresh however long ago `fetched` was sent, and still orders by `fetched`.
    pub(crate) fn persist_confirmed(
        &self,
        models: &IndexMap<String, E>,
        etag: Option<&str>,
        scope: &ModelsCacheScope,
        fetched: FetchStamp,
    ) -> Persisted {
        self.write_entry(models, etag, scope, fetched, true)
    }

    fn write_entry(
        &self,
        models: &IndexMap<String, E>,
        etag: Option<&str>,
        scope: &ModelsCacheScope,
        fetched: FetchStamp,
        renewed: bool,
    ) -> Persisted {
        let _guard = WRITE_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if self
            .disk_stamp(scope)
            .is_some_and(|held| !fetched.replaces(&held))
        {
            tracing::debug!("models cache commit skipped: a newer fetch is already stored");
            return Persisted::NewerOnDisk;
        }
        let cache = ModelsCache {
            fetched_at: fetched.at,
            renewed_at: renewed.then(Utc::now),
            grok_version: Some(xai_grok_version::VERSION.to_string()),
            auth_method: Some(scope.auth_method.clone()),
            origin: Some(scope.origin.clone()),
            identity: Some(scope.identity.clone()),
            etag: etag.map(str::to_string),
            fetch_order: fetched.order,
            models: models.clone(),
        };
        if self.atomic_write(&cache) {
            Persisted::Written
        } else {
            Persisted::IoFailed
        }
    }

    fn disk_stamp(&self, scope: &ModelsCacheScope) -> Option<FetchStamp> {
        let data = read_capped(&self.path, MODELS_CACHE_MAX_BYTES)?;
        let cache: ModelsCache<E> = serde_json::from_slice(&data).ok()?;
        if cache.auth_method.as_ref() != Some(&scope.auth_method)
            || cache.origin.as_deref() != Some(scope.origin.as_str())
            || cache.identity.as_deref() != Some(scope.identity.as_str())
        {
            return None;
        }
        Some(cache.stamp())
    }

    /// Bump `renewed_at` on the entry the fetch stamped `held` wrote for `scope`, extending its TTL without touching
    /// the `fetched_at` content key. False, with nothing written, when the cache holds another entry. The
    /// read-modify-write holds `WRITE_LOCK` and re-reads inside it, so a concurrent in-process commit is never
    /// clobbered.
    pub(crate) async fn renew_ttl(&self, scope: &ModelsCacheScope, held: FetchStamp) -> bool {
        let path = self.path.clone();
        let ttl = self.ttl;
        let scope = scope.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = WRITE_LOCK
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let Some(data) = read_capped(&path, MODELS_CACHE_MAX_BYTES) else {
                return false;
            };
            let Ok(mut cache) = serde_json::from_slice::<ModelsCache<E>>(&data) else {
                return false;
            };
            if cache.auth_method.as_ref() != Some(&scope.auth_method)
                || cache.origin.as_deref() != Some(scope.origin.as_str())
                || cache.identity.as_deref() != Some(scope.identity.as_str())
                || cache.stamp() != held
            {
                tracing::debug!("models cache TTL renewal skipped: the cache holds another fetch");
                return false;
            }
            cache.renewed_at = Some(Utc::now());
            let renewed = ModelsCacheManager {
                path,
                ttl,
                entry: std::marker::PhantomData,
            }
            .atomic_write(&cache);
            if renewed {
                tracing::debug!("models cache TTL renewed");
            }
            true
        })
        .await
        .unwrap_or(false)
    }

    fn atomic_write(&self, cache: &ModelsCache<E>) -> bool {
        let Ok(json) = serde_json::to_vec_pretty(cache) else {
            return false;
        };
        match write_atomic(&self.path, self.ttl, &json, CacheFileMode::Default) {
            Ok(()) => true,
            Err(error) => {
                tracing::debug!(%error, path = %self.path.display(), "models cache write failed");
                false
            }
        }
    }
}
