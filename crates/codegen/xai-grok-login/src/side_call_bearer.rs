//! The bearer for a side-call outside a model turn (static API keys only in the MLX build).

use std::sync::Arc;

use xai_grok_tools::types::api_key_provider::SideCallBearerError;

use crate::AuthManager;
use crate::config::PreferredAuthMethod;
use crate::model::{AuthMode, GrokAuth};

impl AuthManager {
    pub fn side_call_bearer(&self) -> Result<String, SideCallBearerError> {
        resolve_static_api_key(self).ok_or(SideCallBearerError::Missing)
    }

    pub async fn side_call_bearer_async(self: &Arc<Self>) -> Result<String, SideCallBearerError> {
        self.side_call_bearer()
    }
}

pub(crate) fn is_xai_side_call_principal(auth: &GrokAuth) -> bool {
    match auth.auth_mode {
        AuthMode::ApiKey => true,
        AuthMode::Oidc | AuthMode::External | AuthMode::WebLogin => {
            !auth.oidc_issuer.as_deref().is_some_and(is_foreign_issuer)
        }
    }
}

fn is_foreign_issuer(issuer: &str) -> bool {
    reqwest::Url::parse(issuer).is_ok_and(|url| {
        url.host_str()
            .is_some_and(|host| host == "cursor.com" || host.ends_with(".cursor.com"))
    })
}

/// Bearer for tools and pager voice; static-key rules are on [`resolve_static_api_key`].
pub struct SharedAuthKeyProvider(pub Arc<AuthManager>);

impl xai_grok_tools::types::ApiKeyProvider for SharedAuthKeyProvider {
    fn current_api_key(&self) -> Option<String> {
        resolve_static_api_key(&self.0)
    }

    fn current_api_key_async(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + '_>> {
        let key = resolve_static_api_key(&self.0);
        Box::pin(async move { key })
    }

    fn side_call_bearer(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<String, SideCallBearerError>> + Send + '_>,
    > {
        Box::pin(self.0.side_call_bearer_async())
    }
}

/// Precedence: env (`XAI_API_KEY`), then process model key. Never reads `auth.json`.
pub(crate) fn resolve_static_api_key(am: &AuthManager) -> Option<String> {
    if am.grok_com_config().api_key_auth_disabled() {
        return None;
    }
    if matches!(
        am.grok_com_config().effective_preferred_method(),
        Some(PreferredAuthMethod::Oidc)
    ) {
        return None;
    }
    non_empty_key(crate::auth_method::read_xai_api_key_env().ok())
        .or_else(|| am.process_static_api_key())
}

pub(crate) fn non_empty_key(key: Option<String>) -> Option<String> {
    key.map(|k| k.trim().to_owned()).filter(|k| !k.is_empty())
}

/// Per-request bearer for out-of-crate consumers.
pub fn shared_api_key_provider(
    auth_manager: Arc<AuthManager>,
) -> xai_grok_tools::types::SharedApiKeyProvider {
    Arc::new(SharedAuthKeyProvider(auth_manager))
}

#[cfg(test)]
#[path = "side_call_bearer_tests.rs"]
mod tests;
