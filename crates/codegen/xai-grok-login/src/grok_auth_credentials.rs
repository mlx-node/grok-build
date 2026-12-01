use reqwest::RequestBuilder;
use std::sync::Arc;

/// Deployment key (enterprise) sends bare `Bearer`, routed to management key auth.
/// User token sends `Bearer` and `X-XAI-Token-Auth: xai-grok-cli` only when targeting an xAI proxy URL.
/// Deployment key takes precedence when both are present.
#[derive(Clone)]
pub struct GrokAuthCredentials {
    pub user_token: Option<String>,
    pub deployment_key: Option<String>,
    pub alpha_test_key: Option<String>,
    auth_manager: Option<Arc<crate::AuthManager>>,
}

impl std::fmt::Debug for GrokAuthCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GrokAuthCredentials")
            .field(
                "user_token",
                &self.user_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "deployment_key",
                &self.deployment_key.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "mode",
                &if self.auth_manager.is_some() {
                    "live"
                } else {
                    "static"
                },
            )
            .finish()
    }
}

impl GrokAuthCredentials {
    /// Static credentials from a snapshot token. No refresh capability.
    pub fn new(user_token: Option<String>) -> Self {
        Self {
            user_token,
            deployment_key: None,
            alpha_test_key: None,
            auth_manager: None,
        }
    }

    pub fn with_auth_manager(mut self, am: Arc<crate::AuthManager>) -> Self {
        self.auth_manager = Some(am);
        self
    }

    pub fn auth_manager(&self) -> Option<&Arc<crate::AuthManager>> {
        self.auth_manager.as_ref()
    }

    /// Error hint for 401 responses.
    pub fn auth_error_hint(&self) -> &'static str {
        if self.deployment_key.is_some() {
            "Your GROK_DEPLOYMENT_KEY is invalid or expired. Please contact a team admin."
        } else if self.user_token.is_some() {
            "Your auth token is invalid or expired."
        } else {
            "Not authenticated."
        }
    }

    pub fn resolve(&self) -> GrokAuthCredentials {
        if let Some(ref am) = self.auth_manager
            && let Some(auth) = am.current_or_expired()
        {
            let mut creds = self.clone();
            creds.user_token = Some(auth.key);
            creds
        } else {
            self.clone()
        }
    }

    pub async fn resolve_async(&self) -> GrokAuthCredentials {
        self.resolve()
    }

    pub fn apply(&self, builder: RequestBuilder, base_url: &str) -> RequestBuilder {
        if let Some(ref key) = self.deployment_key {
            builder.header("Authorization", format!("Bearer {}", key))
        } else if let Some(ref token) = self.user_token {
            let builder = builder.header("Authorization", format!("Bearer {}", token));
            if xai_grok_shell_base::util::is_cli_chat_proxy_url(base_url) {
                builder.header("X-XAI-Token-Auth", "xai-grok-cli")
            } else {
                builder
            }
        } else {
            builder
        }
    }
}

impl xai_grok_auth::HttpAuth for GrokAuthCredentials {
    fn apply(&self, builder: RequestBuilder, base_url: &str) -> RequestBuilder {
        GrokAuthCredentials::apply(self, builder, base_url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AuthManager, GrokComConfig};
    use std::sync::Arc;

    #[test]
    fn resolve_returns_static_token_when_no_auth_manager() {
        let creds = GrokAuthCredentials::new(Some("static-token".into()));
        assert_eq!(creds.resolve().user_token.as_deref(), Some("static-token"));
    }

    #[test]
    fn resolve_returns_none_when_no_token_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(AuthManager::new(dir.path(), GrokComConfig::default()));
        let creds = GrokAuthCredentials::new(None).with_auth_manager(mgr);
        assert!(creds.resolve().user_token.is_none());
    }
}
