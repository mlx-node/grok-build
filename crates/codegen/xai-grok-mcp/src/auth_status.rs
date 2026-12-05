use std::sync::Arc;

use url::Url;

use crate::credentials::{McpCredentialError, McpCredentialStoreAdapter, ObservedAccessToken};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpOauthDiscovery {
    Disk,
    Network,
}

pub(crate) enum HttpAuthDecision {
    NoOauthSupport,
    ManagerReady {
        manager: Arc<tokio::sync::Mutex<rmcp::transport::auth::AuthorizationManager>>,
        observed: ObservedAccessToken,
    },
    NeedsInteractiveLogin,
    Unreachable,
    /// The credential store could not be read, so whether the server has a sign-in is unknown.
    CredentialsUnavailable(McpCredentialError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StoredAuthVerdict {
    StoredCredentials,
    NeedsLogin,
    Unknown,
}

fn classify_stored_http_auth(
    stored: Option<&rmcp::transport::auth::StoredCredentials>,
) -> StoredAuthVerdict {
    match stored {
        Some(creds) if creds.token_response.is_some() => StoredAuthVerdict::StoredCredentials,
        Some(_) => StoredAuthVerdict::NeedsLogin,
        None => StoredAuthVerdict::Unknown,
    }
}

pub(crate) async fn decide_http_auth_from_disk(server_name: &str, url: &str) -> HttpAuthDecision {
    let Ok(parsed_url) = Url::parse(url) else {
        return HttpAuthDecision::NoOauthSupport;
    };
    let name = server_name.to_string();
    let key_url = parsed_url.clone();
    let loaded =
        tokio::task::spawn_blocking(move || crate::credentials::load_sign_in(&name, &key_url))
            .await
            .unwrap_or_else(|e| Err(McpCredentialError::Task(e.to_string())));
    decide_from_stored(server_name, url, parsed_url, loaded).await
}

async fn decide_from_stored(
    server_name: &str,
    url: &str,
    parsed_url: Url,
    loaded: Result<Option<rmcp::transport::auth::StoredCredentials>, McpCredentialError>,
) -> HttpAuthDecision {
    let stored = match loaded {
        Ok(stored) => stored,
        Err(e) => {
            tracing::warn!(server = server_name, status = e.status(), error = %e, "MCP sign-in unreadable");
            return HttpAuthDecision::CredentialsUnavailable(e);
        }
    };
    match classify_stored_http_auth(stored.as_ref()) {
        StoredAuthVerdict::StoredCredentials => {
            match rmcp::transport::auth::AuthorizationManager::new(url).await {
                Ok(mut manager) => {
                    let adapter =
                        McpCredentialStoreAdapter::new(server_name.to_string(), parsed_url);
                    let observed = adapter.observed();
                    // Seed so reauth does not read this token back as fresh.
                    observed.record(stored.as_ref().and_then(|c| {
                        use oauth2::TokenResponse as _;
                        c.token_response
                            .as_ref()
                            .map(|t| t.access_token().secret().clone())
                    }));
                    manager.set_credential_store(adapter);
                    tracing::info!(
                        server = server_name,
                        "Using stored OAuth credentials (discovery deferred)"
                    );
                    HttpAuthDecision::ManagerReady {
                        manager: Arc::new(tokio::sync::Mutex::new(manager)),
                        observed,
                    }
                }
                Err(e) => {
                    tracing::warn!(server = server_name, %e, "Failed to create OAuth manager");
                    HttpAuthDecision::NoOauthSupport
                }
            }
        }
        StoredAuthVerdict::NeedsLogin => {
            tracing::info!(
                server = server_name,
                "Stored login has no token; authenticate in TUI or set an Authorization header"
            );
            HttpAuthDecision::NeedsInteractiveLogin
        }
        StoredAuthVerdict::Unknown => HttpAuthDecision::NoOauthSupport,
    }
}

#[cfg(test)]
mod tests {
    use xai_grok_secrets::SecretsError;

    use super::*;

    #[test]
    fn stored_auth_classification_matrix() {
        assert_eq!(classify_stored_http_auth(None), StoredAuthVerdict::Unknown);

        let login =
            rmcp::transport::auth::StoredCredentials::new("c".to_string(), None, Vec::new(), None);
        assert_eq!(
            classify_stored_http_auth(Some(&login)),
            StoredAuthVerdict::NeedsLogin,
            "a credential entry without a token is an unfinished login"
        );

        let expired_with_refresh: rmcp::transport::auth::StoredCredentials = serde_json::from_str(
            r#"{"client_id":"c","token_response":{"access_token":"at","token_type":"bearer","expires_in":1,"refresh_token":"rt"}}"#,
        )
        .unwrap();
        assert_eq!(
            classify_stored_http_auth(Some(&expired_with_refresh)),
            StoredAuthVerdict::StoredCredentials,
            "an expired token with a refresh token still classifies as stored"
        );
    }

    #[tokio::test]
    async fn a_locked_store_is_credentials_locked_not_no_oauth_support() {
        let url = "https://mcp.example.com/mcp";
        for (error, status) in [
            (SecretsError::Locked, "credentials_locked"),
            (SecretsError::Denied, "credentials_locked"),
            (SecretsError::Moved, "credentials_moved"),
            (
                SecretsError::Corrupt {
                    path: "credentials.json".into(),
                    detail: "invalid JSON at line 1 column 2".into(),
                },
                "credentials_error",
            ),
        ] {
            let decision =
                decide_from_stored("srv", url, Url::parse(url).unwrap(), Err(error.into())).await;
            match decision {
                HttpAuthDecision::CredentialsUnavailable(e) => assert_eq!(e.status(), status),
                HttpAuthDecision::NoOauthSupport => panic!("{status}: read as no OAuth support"),
                _ => panic!("{status}: not a credential failure"),
            }
        }
    }
}
