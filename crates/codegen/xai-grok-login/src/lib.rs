#![allow(
    unused_imports,
    unused_variables,
    unused_mut,
    unreachable_code,
    dead_code
)]
//! Slimmed authentication subsystem for the local MLX build.
//!
//! Keeps BYOK `[auth_provider.<name>]`, static `XAI_API_KEY` env helpers, and
//! minimal thin no-op stubs for Phase 4B call sites. All xAI OAuth/OIDC/JWT-crypto
//! and `auth.json` flows are removed.
#![deny(clippy::indexing_slicing)]

pub use xai_grok_telemetry::unified_log;

pub mod auth_method;
pub mod auth_provider;
pub mod backend;
pub mod config;
pub mod credential_provider;
pub mod error;
pub mod grok_auth_credentials;
pub mod jwt;
pub mod manager;
pub mod meta;
pub mod model;
pub mod side_call_bearer;
pub mod token_output;
pub mod token_type;

pub use auth_provider::{
    AuthProviderRef, PROVIDER_TIMEOUT_CEILING_SECS, PROVIDER_TOKEN_EXPIRY_SKEW_SECS,
    ProviderRefreshOutcome,
};
#[cfg(any(test, feature = "test-support"))]
pub use auth_provider::{test_backdate_provider_mint, test_counting_provider};
pub use config::{
    CLI_CHAT_PROXY_BASE_URL_DEFAULT, ForceLoginTeam, GrokComConfig, LEGACY_AUTH_SCOPE,
    OAuth2ProviderConfig, OidcAuthConfig, PreferredAuthMethod, XAI_OAUTH2_ISSUER,
    expand_auth_alias, force_login_team_from_env, force_login_team_from_requirements,
    force_login_team_from_requirements_value, is_xai_oauth2_issuer, resolve_force_login_team,
    xai_oauth2_issuer,
};
pub use error::{AuthError, RefreshTokenError, RefreshTokenFailedReason};
pub use jwt::{is_jwt_expired_or_near, parse_jwt_expiration, parse_jwt_subject};
pub use manager::{
    AuthManager, AuthRemedy, CachedTokenState, Login, LoginChanges, LoginSnapshot, SilentRefresh,
};
pub use meta::{AuthMeta, GateInfo};
pub use model::{
    AuthMode, GrokAuth, TOKEN_TTL, UserInfo, default_coding_data_retention_opt_out, is_expired,
    lookup_auth,
};
pub use side_call_bearer::{SharedAuthKeyProvider, shared_api_key_provider};
pub use xai_grok_config_types::AuthProviderConfig;

// ---------------------------------------------------------------------------
// Thin no-op stubs kept only for Phase 4B callers and downstream test targets
// ---------------------------------------------------------------------------

pub mod recovery {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RecoverySource {
        Background,
        Turn,
    }
}

pub mod refresh {
    use std::sync::Arc;

    pub use crate::manager::RefreshReason;
    use crate::error::RefreshTokenFailedReason;
    use crate::model::GrokAuth;

    pub type DiagnosticUploader = Arc<dyn Fn(String) + Send + Sync>;

    #[derive(Debug)]
    pub enum RefreshOutcome {
        Success(Box<GrokAuth>),
        TransientFailure { message: String },
        PermanentFailure(RefreshTokenFailedReason),
    }

    impl RefreshOutcome {
        pub fn success(auth: GrokAuth) -> Self {
            Self::Success(Box::new(auth))
        }

        pub fn transient(msg: impl Into<String>) -> Self {
            Self::TransientFailure {
                message: msg.into(),
            }
        }

        pub fn permanent(reason: RefreshTokenFailedReason, _detail: Option<String>) -> Self {
            Self::PermanentFailure(reason)
        }
    }

    #[async_trait::async_trait]
    pub trait TokenRefresher: Send + Sync {
        async fn refresh(&self, reason: RefreshReason) -> RefreshOutcome;
    }
}
pub use refresh::DiagnosticUploader;

pub mod storage {
    use std::path::{Path, PathBuf};

    use crate::model::AuthStore;

    pub fn auth_json_path(dir: &Path) -> PathBuf {
        dir.join("auth.json")
    }

    pub fn read_auth_json(_path: &Path) -> anyhow::Result<AuthStore> {
        Ok(AuthStore::new())
    }

    pub fn read_api_key(_dir: &Path) -> Option<String> {
        None
    }

    pub fn store_api_key(_dir: &Path, _key: &str) -> anyhow::Result<()> {
        anyhow::bail!("persistent API key storage is disabled; set XAI_API_KEY in the environment")
    }

    pub fn clear_api_key(_dir: &Path) -> anyhow::Result<()> {
        anyhow::bail!("persistent API key storage is disabled; unset XAI_API_KEY in the environment")
    }
}
pub use storage::{auth_json_path, clear_api_key, read_api_key, read_auth_json, store_api_key};

pub mod pre_tui {
    use crate::config::GrokComConfig;
    use crate::model::GrokAuth;

    #[derive(Debug)]
    pub enum PreTuiLoginOutcome {
        SignedIn(Box<GrokAuth>),
        Skipped,
    }

    pub async fn maybe_run_pre_tui_external_login(
        _config: &GrokComConfig,
        _proxy_base_url: String,
        _force_login: bool,
        _is_tty: bool,
    ) -> anyhow::Result<PreTuiLoginOutcome> {
        Ok(PreTuiLoginOutcome::Skipped)
    }
}
pub use pre_tui::{PreTuiLoginOutcome, maybe_run_pre_tui_external_login};

pub mod single_flight {
    use tokio::sync::{mpsc, oneshot};

    use crate::flow::AuthUrlInfo;

    #[derive(Debug)]
    pub enum SubmitCodeError {
        NoPendingAttempt,
        SendFailed(String),
    }

    pub struct AttemptChannels;

    impl AttemptChannels {
        pub fn new(_code_tx: mpsc::Sender<String>, _url_rx: oneshot::Receiver<AuthUrlInfo>) -> Self {
            Self
        }
    }

    #[derive(Default)]
    pub struct AuthSingleFlight;

    impl AuthSingleFlight {
        pub fn cancel(&self) {}

        pub fn cancel_for_client_seq(&self, _seq: u64) {}

        pub fn submit_code(&self, _code: String) -> Result<(), SubmitCodeError> {
            Err(SubmitCodeError::NoPendingAttempt)
        }

        pub fn take_url_rx(&self) -> Option<oneshot::Receiver<AuthUrlInfo>> {
            None
        }
    }
}

pub mod flow {
    use std::sync::Arc;

    use crate::auth_method::has_xai_api_key_env;
    use crate::config::GrokComConfig;
    use crate::manager::AuthManager;
    use crate::model::GrokAuth;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum LoginTransportOverride {
        None,
        ForceLoopback,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum AuthUrlMode {
        Loopback,
        DeviceCode,
        ExternalProvider,
    }

    impl AuthUrlMode {
        pub fn is_external_provider(self) -> bool {
            matches!(self, Self::ExternalProvider)
        }

        pub fn as_wire_str(self) -> &'static str {
            match self {
                Self::Loopback => "loopback",
                Self::DeviceCode => "device_code",
                Self::ExternalProvider => "external_provider",
            }
        }
    }

    #[derive(Debug, Clone)]
    pub struct AuthUrlInfo {
        pub url: String,
        pub mode: AuthUrlMode,
    }

    #[derive(Debug, Clone)]
    pub struct LogoutResult {
        pub was_logged_in: bool,
        pub email: Option<String>,
        pub api_key_still_set: bool,
    }

    pub fn perform_logout<F: FnOnce()>(
        _auth_manager: &AuthManager,
        _scope: Option<&str>,
        on_clear: F,
    ) -> anyhow::Result<LogoutResult> {
        on_clear();
        Ok(LogoutResult {
            was_logged_in: false,
            email: None,
            api_key_still_set: has_xai_api_key_env(),
        })
    }

    pub async fn try_ensure_fresh_auth(
        _config: &GrokComConfig,
        _proxy_base_url: String,
    ) -> Option<GrokAuth> {
        None
    }

    pub async fn try_noninteractive_auth_no_mint(
        _config: &GrokComConfig,
        _proxy_base_url: String,
    ) -> Option<GrokAuth> {
        None
    }

    pub async fn mint_session_noninteractive(_auth_manager: &Arc<AuthManager>) -> Option<GrokAuth> {
        None
    }

    pub async fn ensure_authenticated(
        _config: &GrokComConfig,
        _config_device_flow: Option<bool>,
        _proxy_base_url: String,
        _reauth: bool,
        _on_url: Option<Box<dyn Fn(AuthUrlInfo) + Send + Sync>>,
    ) -> anyhow::Result<GrokAuth> {
        anyhow::bail!("Account login is disabled in the local MLX build.")
    }

    pub async fn ensure_authenticated_or_noninteractive(
        _config: &GrokComConfig,
        _config_device_flow: Option<bool>,
        _proxy_base_url: String,
        _allow_noninteractive: bool,
        _on_url: Option<Box<dyn Fn(AuthUrlInfo) + Send + Sync>>,
    ) -> anyhow::Result<Option<GrokAuth>> {
        Ok(None)
    }

    pub async fn run_cli_login<F>(
        _config: GrokComConfig,
        _config_device_flow: Option<bool>,
        _proxy_base_url: String,
        _oauth: bool,
        _device_auth: bool,
        _devbox: bool,
        _on_event: F,
    ) -> anyhow::Result<bool>
    where
        F: FnMut(&str),
    {
        anyhow::bail!("Account login is disabled in the local MLX build.")
    }
}
pub use flow::{
    AuthUrlInfo, AuthUrlMode, LoginTransportOverride, LogoutResult, ensure_authenticated,
    ensure_authenticated_or_noninteractive, mint_session_noninteractive, perform_logout,
    run_cli_login, try_ensure_fresh_auth, try_noninteractive_auth_no_mint,
};

pub mod attribution {
    use std::sync::Arc;

    use crate::manager::AuthManager;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ConsumerKind {
        SessionRegistryClient,
        IdleResumeModelRefresh,
    }

    #[derive(Debug)]
    pub struct ShellAttribution;

    impl ShellAttribution {
        pub fn new(
            _auth_manager: Arc<AuthManager>,
            _session_id: Option<String>,
        ) -> xai_grok_sampler::SharedAttributionCallback {
            Arc::new(Self)
        }

        pub fn new_tool_callback(
            _auth_manager: Arc<AuthManager>,
            _session_id: Option<String>,
        ) -> xai_grok_tools::attribution::SharedAttributionCallback {
            Arc::new(Self)
        }
    }

    impl xai_grok_sampler::Auth401AttributionCallback for ShellAttribution {
        fn record_401(
            &self,
            _consumer: xai_grok_sampler::SamplingConsumer,
            _sent_bearer_suffix: Option<&str>,
        ) {
        }
    }

    impl xai_grok_tools::attribution::Auth401AttributionCallback for ShellAttribution {
        fn record_401(
            &self,
            _consumer: xai_grok_tools::attribution::ToolConsumer,
            _sent_bearer_suffix: Option<&str>,
        ) {
        }
    }

    pub fn record_consumer_401(
        _auth_manager: &AuthManager,
        _session_id: Option<&str>,
        _kind: ConsumerKind,
        _op: &str,
        _sent_bearer_suffix: Option<&str>,
    ) {
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn reset_test_emit_count() {}

    #[cfg(any(test, feature = "test-support"))]
    pub fn test_emit_count() -> usize {
        0
    }
}
