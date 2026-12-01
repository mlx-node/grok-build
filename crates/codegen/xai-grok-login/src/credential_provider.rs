use std::sync::Arc;

use reqwest::RequestBuilder;
use xai_grok_auth::{AuthCredentialProvider, CredentialSnapshot, HttpAuth};

use crate::AuthManager;
use crate::backend::{ActiveAuthBackend, AuthBackend};
use crate::grok_auth_credentials::GrokAuthCredentials;

/// `api_key.id` for the active credential: hash the stable API key, never the OIDC bearer (which rotates).
/// `None` for non-API-key auth.
fn api_key_id_for(auth: Option<&crate::GrokAuth>) -> Option<String> {
    auth.filter(|a| matches!(a.auth_mode, crate::AuthMode::ApiKey))
        .map(|a| xai_grok_telemetry::config::deployment_id_from_key(&a.key))
}

/// Sampler [`BearerResolver`](xai_grok_sampler::BearerResolver) over a live [`AuthManager`].
pub struct WireValidBearerResolver(pub Arc<AuthManager>);

impl WireValidBearerResolver {
    pub fn shared(auth_manager: Arc<AuthManager>) -> xai_grok_sampler::SharedBearerResolver {
        Arc::new(Self(auth_manager))
    }
}

impl std::fmt::Debug for WireValidBearerResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WireValidBearerResolver").finish()
    }
}

impl xai_grok_sampler::BearerResolver for WireValidBearerResolver {
    fn current_bearer(&self) -> Option<String> {
        if !ActiveAuthBackend::default().is_xai_authority() {
            return None;
        }
        self.0.current_wire_valid().map(|a| a.key)
    }

    fn prepare_for_send(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

/// Resolves a snapshot's `deployment_id` from an enterprise deployment key.
pub type DeploymentIdResolver =
    std::sync::Arc<dyn Fn(Option<&str>) -> Option<String> + Send + Sync>;

/// Wraps the live `AuthManager` and optional static deployment credentials.
pub struct ShellAuthCredentialProvider {
    auth_manager: Arc<AuthManager>,
    static_credentials: GrokAuthCredentials,
    deployment_id_resolver: DeploymentIdResolver,
}

impl ShellAuthCredentialProvider {
    pub fn new(
        auth_manager: Arc<AuthManager>,
        deployment_key: Option<String>,
        alpha_test_key: Option<String>,
    ) -> Self {
        Self::with_deployment_id_resolver(
            auth_manager,
            deployment_key,
            alpha_test_key,
            std::sync::Arc::new(|_| None),
        )
    }

    pub fn with_deployment_id_resolver(
        auth_manager: Arc<AuthManager>,
        deployment_key: Option<String>,
        alpha_test_key: Option<String>,
        deployment_id_resolver: DeploymentIdResolver,
    ) -> Self {
        let mut static_credentials = GrokAuthCredentials::new(None);
        static_credentials.deployment_key = deployment_key;
        static_credentials.alpha_test_key = alpha_test_key;
        Self {
            auth_manager,
            static_credentials,
            deployment_id_resolver,
        }
    }
}

impl std::fmt::Debug for ShellAuthCredentialProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellAuthCredentialProvider")
            .field("auth_manager", &"<configured>")
            .finish()
    }
}

impl HttpAuth for ShellAuthCredentialProvider {
    fn apply(&self, builder: RequestBuilder, base_url: &str) -> RequestBuilder {
        let mut creds = self.static_credentials.clone();
        if creds.deployment_key.is_none()
            && ActiveAuthBackend::default().is_xai_authority()
            && let Some(auth) = self.auth_manager.current_wire_valid()
        {
            creds.user_token = Some(auth.key);
        }
        creds.apply(builder, base_url)
    }
}

#[async_trait::async_trait]
impl AuthCredentialProvider for ShellAuthCredentialProvider {
    fn snapshot(&self) -> CredentialSnapshot {
        if let Some(ref dk) = self.static_credentials.deployment_key {
            return CredentialSnapshot {
                token: Some(dk.clone()),
                deployment_id: (self.deployment_id_resolver)(Some(dk)),
                ..Default::default()
            };
        }
        let identity = self.auth_manager.current_or_expired();
        let user_id = identity.as_ref().map(|a| a.user_id.clone());
        let team_id = identity.as_ref().and_then(|a| a.team_id.clone());
        let organization_id = identity.as_ref().and_then(|a| a.organization_id.clone());
        let api_key_id = api_key_id_for(identity.as_ref());
        let token = ActiveAuthBackend::default()
            .is_xai_authority()
            .then(|| self.auth_manager.current_wire_valid().map(|a| a.key))
            .flatten();
        CredentialSnapshot {
            token,
            user_id,
            team_id,
            deployment_id: None,
            api_key_id,
            organization_id,
        }
    }

    async fn refresh_after_unauthorized(&self) -> bool {
        false
    }

    fn needs_token_auth_header(&self) -> bool {
        self.static_credentials.deployment_key.is_none()
    }
}

/// Email for the external OTEL stream. OIDC/gateway only; never API-key,
/// WebLogin, or a blank address.
pub fn oauth_gateway_email_from_auth(auth: &crate::GrokAuth) -> Option<String> {
    match auth.auth_mode {
        crate::AuthMode::Oidc | crate::AuthMode::External => {
            auth.email.clone().filter(|e| !e.is_empty())
        }
        crate::AuthMode::ApiKey | crate::AuthMode::WebLogin => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AuthMode, GrokAuth, GrokComConfig};
    use xai_grok_auth::AuthCredentialProvider;
    use xai_grok_sampler::BearerResolver;

    fn make_manager(dir: &tempfile::TempDir) -> Arc<AuthManager> {
        Arc::new(AuthManager::new(dir.path(), GrokComConfig::default()))
    }

    #[test]
    fn wire_valid_resolver_returns_none_in_mlx_build() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = make_manager(&dir);
        let resolver = WireValidBearerResolver(mgr);
        assert_eq!(resolver.current_bearer(), None);
    }

    #[test]
    fn no_token_when_auth_manager_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = make_manager(&dir);
        let provider = ShellAuthCredentialProvider::new(mgr, None, None);

        let snap = provider.snapshot();
        assert!(snap.token.is_none());
        assert!(snap.user_id.is_none());
    }

    #[tokio::test]
    async fn refresh_after_unauthorized_is_noop() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = make_manager(&dir);
        let provider =
            ShellAuthCredentialProvider::new(mgr, Some("deployment-key".to_string()), None);
        assert!(!provider.refresh_after_unauthorized().await);
    }

    #[test]
    fn snapshot_populates_deployment_id() {
        use xai_grok_telemetry::config::deployment_id_from_key;
        let dir = tempfile::tempdir().unwrap();
        let dep = ShellAuthCredentialProvider::with_deployment_id_resolver(
            make_manager(&dir),
            Some("xai-token-EX".into()),
            None,
            std::sync::Arc::new(|k: Option<&str>| {
                k.filter(|s| !s.is_empty()).map(deployment_id_from_key)
            }),
        )
        .snapshot();
        assert_eq!(
            dep.deployment_id.as_deref(),
            Some(deployment_id_from_key("xai-token-EX").as_str())
        );
        assert_eq!(dep.token.as_deref(), Some("xai-token-EX"));
        assert!(dep.api_key_id.is_none());
        assert!(dep.user_id.is_none());
    }

    #[test]
    fn oauth_gateway_email_oidc_and_external_only() {
        let oidc = GrokAuth {
            auth_mode: AuthMode::Oidc,
            email: Some("alice@corp.example".into()),
            ..GrokAuth::test_default()
        };
        assert_eq!(
            oauth_gateway_email_from_auth(&oidc).as_deref(),
            Some("alice@corp.example")
        );

        let external = GrokAuth {
            auth_mode: AuthMode::External,
            email: Some("bob@gateway.example".into()),
            ..GrokAuth::test_default()
        };
        assert_eq!(
            oauth_gateway_email_from_auth(&external).as_deref(),
            Some("bob@gateway.example")
        );

        let blank = GrokAuth {
            auth_mode: AuthMode::Oidc,
            email: Some(String::new()),
            ..GrokAuth::test_default()
        };
        assert_eq!(oauth_gateway_email_from_auth(&blank), None);

        let api = GrokAuth {
            auth_mode: AuthMode::ApiKey,
            email: Some("should-not-export@example.com".into()),
            ..GrokAuth::test_default()
        };
        assert_eq!(oauth_gateway_email_from_auth(&api), None);
    }
}
