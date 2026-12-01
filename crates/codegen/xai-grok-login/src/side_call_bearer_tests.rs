use std::sync::Arc;

use base64::Engine as _;
use chrono::{Duration, Utc};
use pretty_assertions::assert_eq;
use xai_grok_shell_base::env::EnvVarGuard;
use xai_grok_tools::types::api_key_provider::SideCallBearerError;

use super::is_xai_side_call_principal;
use crate::config::{GrokComConfig, XAI_OAUTH2_ISSUER};
use crate::{AuthManager, AuthMode, GrokAuth};

const FOREIGN_ISSUER: &str = "https://cursor.com";

fn unsigned_jwt(header: &str, payload: &str) -> String {
    let enc = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    format!("{}.{}.sig", enc.encode(header), enc.encode(payload))
}

fn foreign_access_token() -> String {
    unsigned_jwt(
        r#"{"alg":"RS256","typ":"at+jwt"}"#,
        &format!(r#"{{"iss":"{FOREIGN_ISSUER}","sub":"user-1"}}"#),
    )
}

fn session(key: &str, mode: AuthMode, issuer: Option<&str>) -> GrokAuth {
    GrokAuth {
        key: key.to_owned(),
        auth_mode: mode,
        oidc_issuer: issuer.map(str::to_owned),
        refresh_token: Some("rt".to_owned()),
        expires_at: Some(Utc::now() + Duration::hours(1)),
        ..GrokAuth::test_default()
    }
}

fn api_key(key: &str) -> GrokAuth {
    GrokAuth {
        key: key.to_owned(),
        auth_mode: AuthMode::ApiKey,
        oidc_issuer: None,
        expires_at: None,
        ..GrokAuth::test_default()
    }
}

fn static_key_guards() -> EnvVarGuard {
    EnvVarGuard::remove("XAI_API_KEY")
        .and_remove("GROK_CODE_XAI_API_KEY")
        .and_remove("GROK_AUTH_PATH")
}

#[test]
fn only_a_foreign_credential_is_refused() {
    assert!(is_xai_side_call_principal(&api_key("xai-plain-key")));
    assert!(is_xai_side_call_principal(&session(
        "opaque",
        AuthMode::Oidc,
        Some(XAI_OAUTH2_ISSUER)
    )));
    assert!(is_xai_side_call_principal(&session(
        "opaque",
        AuthMode::Oidc,
        Some("https://idp.acme.example")
    )));
    assert!(is_xai_side_call_principal(&session(
        "bare-provider-token",
        AuthMode::External,
        None
    )));
    assert!(is_xai_side_call_principal(&session(
        "legacy",
        AuthMode::WebLogin,
        None
    )));

    assert!(!is_xai_side_call_principal(&session(
        &foreign_access_token(),
        AuthMode::Oidc,
        Some(FOREIGN_ISSUER)
    )));
    assert!(!is_xai_side_call_principal(&session(
        &foreign_access_token(),
        AuthMode::Oidc,
        Some("https://api.cursor.com")
    )));
    assert!(is_xai_side_call_principal(&session(
        "opaque",
        AuthMode::Oidc,
        Some("https://cursor.com.evil.test")
    )));
}

#[test]
#[serial_test::serial]
fn no_credential_is_missing_not_a_fallback() {
    let _guards = static_key_guards();
    let dir = tempfile::tempdir().unwrap();
    let mgr = Arc::new(AuthManager::new(dir.path(), GrokComConfig::default()));

    assert_eq!(Err(SideCallBearerError::Missing), mgr.side_call_bearer());
}

#[test]
#[serial_test::serial]
fn static_key_is_returned_for_side_calls() {
    let _guards = static_key_guards();
    let dir = tempfile::tempdir().unwrap();
    let mgr = Arc::new(AuthManager::new(dir.path(), GrokComConfig::default()));
    mgr.set_process_static_api_key(Some("xai-static-key".to_owned()));

    assert_eq!(Ok("xai-static-key".to_owned()), mgr.side_call_bearer());
}

#[test]
#[serial_test::serial]
fn env_api_key_outranks_process_static_key() {
    let _guards = static_key_guards().and_set("XAI_API_KEY", "xai-env-key");
    let dir = tempfile::tempdir().unwrap();
    let mgr = Arc::new(AuthManager::new(dir.path(), GrokComConfig::default()));
    mgr.set_process_static_api_key(Some("xai-static-key".to_owned()));

    assert_eq!(Ok("xai-env-key".to_owned()), mgr.side_call_bearer());
}
