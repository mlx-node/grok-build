//! HTTP binding for the `/v1/models` catalog endpoint.

use std::future::Future;
use std::pin::Pin;

use super::{ModelFetchAuth, ModelsPrefetch, fetch_models_uncommitted, models_fetch_enabled};
use crate::agent::config::{self, ModelEntry};
use xai_grok_login::GrokAuth;

/// Boxed future returned by [`ModelsEndpoint::fetch_models`].
pub(crate) type ModelsFetchFuture =
    Pin<Box<dyn Future<Output = ModelsPrefetch<ModelEntry>> + Send>>;

/// The `/v1/models` fetch behind a trait so tests can inject a fake. A fetch writes nothing to the disk cache: the
/// caller commits it once it knows the rows are still for its endpoint and login.
pub(crate) trait ModelsEndpoint: Send + Sync {
    fn fetch_models(
        &self,
        endpoints: config::EndpointsConfig,
        auth: Option<GrokAuth>,
        fetch_auth: ModelFetchAuth,
    ) -> ModelsFetchFuture;
}

/// The default implementation: the real `/v1/models` fetch.
pub(crate) struct HttpModelsEndpoint;

impl ModelsEndpoint for HttpModelsEndpoint {
    fn fetch_models(
        &self,
        endpoints: config::EndpointsConfig,
        auth: Option<GrokAuth>,
        fetch_auth: ModelFetchAuth,
    ) -> ModelsFetchFuture {
        Box::pin(fetch_models_async(endpoints, auth, fetch_auth))
    }
}

async fn fetch_models_async(
    endpoints: config::EndpointsConfig,
    auth: Option<GrokAuth>,
    fetch_auth: ModelFetchAuth,
) -> ModelsPrefetch<ModelEntry> {
    tokio::task::spawn_blocking(move || {
        let remote_fetch_enabled = models_fetch_enabled(&endpoints, auth.as_ref());
        fetch_models_uncommitted(&endpoints, auth.as_ref(), fetch_auth, remote_fetch_enabled)
    })
    .await
    .unwrap_or(ModelsPrefetch::Unavailable)
}
