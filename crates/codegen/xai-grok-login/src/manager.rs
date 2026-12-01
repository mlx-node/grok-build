//! Slimmed `AuthManager` for the local MLX build.
//!
//! Never reads `auth.json` or `GROK_AUTH`, never runs OAuth/OIDC flows, never
//! spawns proactive refresh loops or system-power listeners. Holds only the
//! optional process static API key and `GrokComConfig`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration as StdDuration;

use tokio_util::sync::CancellationToken;

use crate::config::GrokComConfig;
use crate::error::AuthError;
use crate::model::GrokAuth;
use crate::side_call_bearer::{non_empty_key, resolve_static_api_key};
use crate::token_type::TokenType;

/// Why a token refresh is being requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshReason {
    PreRequest,
    ServerRejected,
}

pub const BEST_EFFORT_REFRESH_TIMEOUT: StdDuration = StdDuration::from_secs(20);
pub const PROACTIVE_MIN_SLEEP: StdDuration = StdDuration::from_secs(10);

/// Point-in-time classification of the cached credential.
#[derive(Debug, Clone)]
pub enum CachedTokenState {
    None,
    Valid(Box<GrokAuth>),
    Expired,
}

/// Outcome of a silent refresh attempt.
#[derive(Debug)]
pub enum SilentRefresh {
    Renewed(Box<GrokAuth>),
    Failed(AuthRemedy),
}

/// Outcome of a bounded refresh attempt.
#[derive(Debug)]
pub enum BoundedRefresh {
    Resolved(Box<Result<GrokAuth, AuthError>>),
    DeadlineElapsed,
}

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
    refresh_notify: Arc<tokio::sync::Notify>,
}

impl AuthManager {
    pub fn new(grok_home: &Path, grok_com_config: GrokComConfig) -> Self {
        Self {
            path: grok_home.join("auth.json"),
            grok_com_config,
            process_static_api_key: parking_lot::RwLock::new(None),
            first_party_env_api_key_ok: AtomicBool::new(true),
            refresh_notify: Arc::new(tokio::sync::Notify::new()),
        }
    }

    pub fn new_with_proxy_base_url(
        grok_home: &Path,
        grok_com_config: GrokComConfig,
        _proxy_base_url: String,
    ) -> Self {
        Self::new(grok_home, grok_com_config)
    }

    pub fn with_proxy_base_url(self, _proxy_base_url: impl Into<String>) -> Self {
        self
    }

    pub fn configure_refresher(
        self: &Arc<Self>,
        _auth_provider_command: Option<String>,
        _diagnostic_uploader: Option<crate::refresh::DiagnosticUploader>,
    ) {
    }

    pub fn set_refresher(&self, _refresher: Arc<dyn crate::refresh::TokenRefresher>) {}

    pub fn start_system_power_listener(self: &Arc<Self>) {}

    pub fn start_proactive_refresh(self: &Arc<Self>, _cancel: CancellationToken) {}

    pub fn proactive_refresh_started(&self) -> bool {
        false
    }

    pub fn prewarm_auth_refresh(self: &Arc<Self>, _cancel: CancellationToken) {}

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

    pub fn cached_token_state(&self) -> CachedTokenState {
        CachedTokenState::None
    }

    pub async fn auth(self: &Arc<Self>) -> Result<GrokAuth, AuthError> {
        Err(AuthError::NotLoggedIn)
    }

    pub async fn get_valid_token(self: &Arc<Self>) -> Result<String, AuthError> {
        Err(AuthError::NotLoggedIn)
    }

    pub async fn silent_refresh(self: &Arc<Self>) -> SilentRefresh {
        SilentRefresh::Failed(AuthRemedy)
    }

    pub async fn refresh_chain(
        self: &Arc<Self>,
        _token_type: TokenType,
        _reason: RefreshReason,
    ) -> Result<GrokAuth, AuthError> {
        Err(AuthError::NotLoggedIn)
    }

    pub async fn refresh_chain_bounded(
        self: &Arc<Self>,
        _token_type: TokenType,
        _reason: RefreshReason,
        _timeout: StdDuration,
    ) -> Result<GrokAuth, AuthError> {
        Err(AuthError::NotLoggedIn)
    }

    pub async fn refresh_chain_bounded_outcome(
        self: &Arc<Self>,
        _token_type: TokenType,
        _reason: RefreshReason,
        _timeout: StdDuration,
    ) -> BoundedRefresh {
        BoundedRefresh::Resolved(Box::new(Err(AuthError::NotLoggedIn)))
    }

    pub async fn try_recover_unauthorized(
        self: &Arc<Self>,
        _source: crate::recovery::RecoverySource,
    ) -> bool {
        false
    }

    pub fn auth_remedy(&self) -> AuthRemedy {
        AuthRemedy
    }

    pub fn pick_up_sibling_token(&self) -> bool {
        false
    }

    pub async fn wait_for_token_refresh(&self, _timeout: StdDuration) -> bool {
        false
    }

    pub fn refresh_notifier(&self) -> Arc<tokio::sync::Notify> {
        self.refresh_notify.clone()
    }

    pub fn read_disk_auth(&self) -> Option<GrokAuth> {
        None
    }

    pub fn force_reload_from_disk(&self) {}

    pub async fn update(&self, _auth: GrokAuth) -> anyhow::Result<()> {
        Ok(())
    }

    pub async fn save_without_enrichment(&self, _auth: GrokAuth) -> anyhow::Result<()> {
        Ok(())
    }

    pub async fn hydrate_can_administer_team(
        &self,
        _email: Option<&str>,
        _team_id: Option<&str>,
    ) -> Option<bool> {
        None
    }

    pub fn hot_swap(&self, _auth: GrokAuth) {}

    pub fn clear(&self) -> anyhow::Result<()> {
        Ok(())
    }

    pub fn clear_in_memory(&self) {}

    pub fn remove_scope(&self, _scope: &str) -> anyhow::Result<()> {
        Ok(())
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

    #[cfg(any(test, feature = "test-support"))]
    pub fn record_permanent_failure(
        &self,
        _token_key: String,
        _error: crate::error::RefreshTokenFailedError,
    ) {
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn permanent_failure(&self) -> Option<crate::error::RefreshTokenFailedError> {
        None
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
        assert!(mgr.read_disk_auth().is_none());
        assert!(matches!(mgr.cached_token_state(), CachedTokenState::None));
        assert!(matches!(mgr.silent_refresh().await, SilentRefresh::Failed(_)));
        assert!(mgr.auth().await.is_err());
        assert!(!mgr.proactive_refresh_started());
    }
}
