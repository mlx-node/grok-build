//! Slimmed `AuthManager` for the local MLX build.
//!
//! Never reads `auth.json` or `GROK_AUTH`, never runs OAuth/OIDC flows, never
//! spawns proactive refresh loops or system-power listeners. Holds only the
//! optional process static API key and `GrokComConfig`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::config::GrokComConfig;
use crate::error::AuthError;
use crate::model::GrokAuth;
use crate::side_call_bearer::{non_empty_key, resolve_static_api_key};

/// Remedy guidance for an auth failure (non-self-healing in the MLX build).
#[derive(Debug, Clone, Default)]
pub struct AuthRemedy;

impl AuthRemedy {
    pub fn advice(&self) -> Option<&str> {
        None
    }

    pub fn turn_error_type(&self) -> &'static str {
        "auth"
    }

    pub fn after_retries_exhausted(&self) -> Self {
        Self
    }

    pub fn is_self_healing(&self) -> bool {
        false
    }
}

/// Account identity snapshot types kept for public re-export compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Login {
    SignedOut,
    Opaque,
    Account(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginSnapshot {
    pub login: Login,
    pub generation: u64,
}

#[derive(Debug, Clone)]
pub struct LoginChanges(tokio::sync::watch::Receiver<LoginSnapshot>);

impl LoginChanges {
    pub fn snapshot(&mut self) -> LoginSnapshot {
        self.0.borrow_and_update().clone()
    }

    pub async fn changed(&mut self) -> Result<(), tokio::sync::watch::error::RecvError> {
        self.0.changed().await
    }

    pub fn has_changed(&self) -> bool {
        self.0.has_changed().unwrap_or(false)
    }
}

impl std::fmt::Debug for AuthManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthManager").finish_non_exhaustive()
    }
}

/// Slimmed credential holder: holds only `process_static_api_key` and `GrokComConfig`.
pub struct AuthManager {
    path: PathBuf,
    grok_com_config: GrokComConfig,
    process_static_api_key: parking_lot::RwLock<Option<String>>,
    first_party_env_api_key_ok: AtomicBool,
}

impl AuthManager {
    pub fn new(grok_home: &Path, grok_com_config: GrokComConfig) -> Self {
        Self {
            path: grok_home.join("auth.json"),
            grok_com_config,
            process_static_api_key: parking_lot::RwLock::new(None),
            first_party_env_api_key_ok: AtomicBool::new(true),
        }
    }

    pub fn current(&self) -> Option<GrokAuth> {
        None
    }

    pub fn current_or_expired(&self) -> Option<GrokAuth> {
        None
    }

    pub fn current_wire_valid(&self) -> Option<GrokAuth> {
        None
    }

    pub fn expired_auth(&self) -> Option<GrokAuth> {
        None
    }

    pub fn is_expired(&self) -> bool {
        false
    }

    pub fn has_usable_token(&self) -> bool {
        false
    }

    pub async fn auth(self: &Arc<Self>) -> Result<GrokAuth, AuthError> {
        Err(AuthError::NotLoggedIn)
    }

    pub async fn get_valid_token(self: &Arc<Self>) -> Result<String, AuthError> {
        Err(AuthError::NotLoggedIn)
    }

    pub fn auth_remedy(&self) -> AuthRemedy {
        AuthRemedy
    }

    pub fn grok_com_config(&self) -> &GrokComConfig {
        &self.grok_com_config
    }

    pub fn is_data_collection_disabled(&self) -> bool {
        true
    }

    pub fn first_party_env_api_key_ok(&self) -> bool {
        self.first_party_env_api_key_ok.load(Ordering::Relaxed)
    }

    pub fn set_first_party_env_api_key_ok(&self, ok: bool) {
        self.first_party_env_api_key_ok.store(ok, Ordering::Relaxed);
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

    pub fn auth_json_path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn auth_manager_never_reads_auth_json_or_refreshes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("auth.json"),
            r#"{"https://auth.x.ai::client":{"key":"leaked-token","auth_mode":"oidc","create_time":"2026-01-01T00:00:00Z","user_id":"u"}}"#,
        )
        .unwrap();
        let mgr = Arc::new(AuthManager::new(dir.path(), GrokComConfig::default()));
        assert!(mgr.current().is_none());
        assert!(mgr.current_or_expired().is_none());
        assert!(mgr.auth().await.is_err());
    }
}
