//! `AuthManager` for the local MLX build.
//!
//! There is no account login: it never reads `auth.json` or `GROK_AUTH`, never runs a
//! login flow and never refreshes. It holds the process static API key and `GrokComConfig`;
//! its session getters always report no session.

use std::sync::Arc;

use crate::config::GrokComConfig;
use crate::error::AuthError;
use crate::model::GrokAuth;
use crate::side_call_bearer::{non_empty_key, resolve_static_api_key};

impl std::fmt::Debug for AuthManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthManager").finish_non_exhaustive()
    }
}

pub struct AuthManager {
    grok_com_config: GrokComConfig,
    process_static_api_key: parking_lot::RwLock<Option<String>>,
}

impl AuthManager {
    pub fn new(grok_com_config: GrokComConfig) -> Self {
        Self {
            grok_com_config,
            process_static_api_key: parking_lot::RwLock::new(None),
        }
    }

    pub fn current(&self) -> Option<GrokAuth> {
        None
    }

    pub fn current_or_expired(&self) -> Option<GrokAuth> {
        None
    }

    pub async fn auth(self: &Arc<Self>) -> Result<GrokAuth, AuthError> {
        Err(AuthError::NotLoggedIn)
    }

    pub async fn get_valid_token(self: &Arc<Self>) -> Result<String, AuthError> {
        Err(AuthError::NotLoggedIn)
    }

    pub fn grok_com_config(&self) -> &GrokComConfig {
        &self.grok_com_config
    }

    pub fn is_data_collection_disabled(&self) -> bool {
        true
    }

    pub fn set_process_static_api_key(&self, key: Option<String>) {
        *self.process_static_api_key.write() = non_empty_key(key);
    }

    pub(crate) fn process_static_api_key(&self) -> Option<String> {
        self.process_static_api_key.read().clone()
    }

    pub fn static_api_key_for_export(&self) -> Option<String> {
        resolve_static_api_key(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn auth_manager_holds_only_the_static_key_and_config() {
        let config = GrokComConfig {
            token_header: "custom-header".to_owned(),
            ..GrokComConfig::default()
        };
        let mgr = Arc::new(AuthManager::new(config));
        assert_eq!(mgr.grok_com_config().token_header, "custom-header");

        assert!(mgr.current().is_none());
        assert!(mgr.current_or_expired().is_none());
        assert!(matches!(mgr.auth().await, Err(AuthError::NotLoggedIn)));
        assert!(matches!(
            mgr.get_valid_token().await,
            Err(AuthError::NotLoggedIn)
        ));
        assert!(mgr.is_data_collection_disabled());

        mgr.set_process_static_api_key(Some("byok-key".to_owned()));
        assert_eq!(mgr.process_static_api_key().as_deref(), Some("byok-key"));
        mgr.set_process_static_api_key(Some("  ".to_owned()));
        assert_eq!(mgr.process_static_api_key(), None);
    }
}
