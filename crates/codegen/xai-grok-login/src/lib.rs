#![allow(
    unused_imports,
    unused_variables,
    unused_mut,
    unreachable_code,
    dead_code
)]
//! Slimmed authentication subsystem for the local MLX build.
//!
//! Keeps BYOK `[auth_provider.<name>]` and static `XAI_API_KEY` env helpers.
//! All xAI OAuth/OIDC/JWT-crypto and `auth.json` flows are removed.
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
