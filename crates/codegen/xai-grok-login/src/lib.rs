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
pub use manager::{AuthManager, AuthRemedy, Login, LoginChanges, LoginSnapshot};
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
    }

    impl xai_grok_sampler::Auth401AttributionCallback for ShellAttribution {
        fn record_401(
            &self,
            _consumer: xai_grok_sampler::SamplingConsumer,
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
