//! An identity provider for the tests of token tasks, and of the flows that start them.

use std::sync::Arc;
use std::time::Duration;

use axum::response::IntoResponse as _;
use rmcp::transport::auth::{AuthorizationManager, CredentialStore as _, StoredCredentials};
use url::Url;
use xai_grok_secrets::CredentialStore;

use crate::credentials::{McpCredentialStoreAdapter, ObservedAccessToken};
use crate::rmcp;

/// The refresh tokens an identity provider was sent, in the order they arrived.
pub(crate) type Spent = Arc<parking_lot::Mutex<Vec<String>>>;

/// An identity provider on one origin, as most are: its OAuth metadata at
/// `/.well-known/oauth-authorization-server`, and at `/token` a token endpoint that rotates the
/// refresh token on every use and rejects a spent one with `invalid_grant`, like IdPs with
/// refresh-token rotation. Slow enough that two refreshers overlap. A request is answered in full
/// even when its client hangs up, as an IdP does. Returns the origin.
pub(crate) async fn rotating_identity_provider() -> (String, Spent) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let metadata = serde_json::json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/authorize"),
        "token_endpoint": format!("{origin}/token"),
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"],
    });
    let spent = Spent::default();
    let current = Arc::new(tokio::sync::Mutex::new(0u32));
    let seen = Arc::clone(&spent);
    let app = axum::Router::new()
        .route(
            "/.well-known/oauth-authorization-server",
            axum::routing::get(move || async move { axum::Json(metadata) }),
        )
        .route(
            "/token",
            axum::routing::post(move |body: axum::body::Bytes| {
                let seen = Arc::clone(&seen);
                let current = Arc::clone(&current);
                let answer = async move {
                    let refresh = url::form_urlencoded::parse(&body)
                        .find(|(k, _)| k == "refresh_token")
                        .map(|(_, v)| v.into_owned())
                        .unwrap_or_default();
                    seen.lock().push(refresh.clone());
                    let mut generation = current.lock().await;
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    if refresh != format!("rt-{generation}") {
                        return (
                            axum::http::StatusCode::BAD_REQUEST,
                            axum::Json(serde_json::json!({"error": "invalid_grant"})),
                        )
                            .into_response();
                    }
                    *generation += 1;
                    axum::Json(serde_json::json!({
                        "access_token": format!("at-{generation}"),
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "refresh_token": format!("rt-{generation}"),
                    }))
                    .into_response()
                };
                async move { tokio::spawn(answer).await.unwrap() }
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (origin, spent)
}

/// Polls `work` until the token endpoint has received `requests` refresh requests, then drops it:
/// the caller gives up while the identity provider is still answering.
pub(crate) async fn cancel_once_the_endpoint_has(
    work: impl std::future::Future,
    spent: &parking_lot::Mutex<Vec<String>>,
    requests: usize,
) {
    tokio::pin!(work);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while spent.lock().len() < requests {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the token request never arrived"
        );
        tokio::select! {
            _ = &mut work => panic!("finished before the token endpoint answered"),
            () = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    }
}

/// Runs `work` on a runtime of its own, as a session does, and drops that runtime once the token
/// endpoint got its first request: the session closes while the identity provider answers.
pub(crate) fn close_the_session_during_the_token_request(
    work: impl std::future::Future,
    spent: &Spent,
) {
    let session = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    session.block_on(cancel_once_the_endpoint_has(work, spent, 1));
    drop(session);
}

/// A sign-in to the provider whose refresh token `rt-0` it has not spent yet; `expired` when its
/// access token must be refreshed before use.
pub(crate) fn unspent_sign_in(expired: bool) -> StoredCredentials {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let received_at = if expired { now - 3600 } else { now };
    serde_json::from_value(serde_json::json!({
        "client_id": "c",
        "token_response": {
            "access_token": "at-0",
            "token_type": "bearer",
            "expires_in": 60,
            "refresh_token": "rt-0",
        },
        "token_received_at": received_at,
    }))
    .unwrap()
}

/// An identity provider on a runtime of its own, and a store in a home of its own holding an
/// unspent sign-in of `server` at the MCP URL on the provider's origin.
pub(crate) struct SignedIn {
    pub(crate) idp: tokio::runtime::Runtime,
    pub(crate) url: Url,
    pub(crate) spent: Spent,
    server: String,
    store: CredentialStore,
    _home: tempfile::TempDir,
}

impl SignedIn {
    pub(crate) fn new(server: &str) -> Self {
        let idp = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (origin, spent) = idp.block_on(rotating_identity_provider());
        let url = Url::parse(&format!("{origin}/mcp")).unwrap();
        let home = tempfile::tempdir().unwrap();
        let store =
            xai_grok_secrets::open_at(home.path(), xai_grok_config::CredentialStoreSetting::File)
                .unwrap();
        let signed_in = Self {
            idp,
            url,
            spent,
            server: server.to_owned(),
            store,
            _home: home,
        };
        signed_in
            .idp
            .block_on(signed_in.adapter().save(unspent_sign_in(false)))
            .unwrap();
        signed_in
    }

    fn adapter(&self) -> McpCredentialStoreAdapter {
        McpCredentialStoreAdapter::with_store(&self.server, &self.url, self.store.clone())
    }

    /// A manager of the sign-in as a session has it before its first reauth: discovery has not
    /// run, and the stored access token is the one it served.
    pub(crate) fn manager(&self) -> (AuthorizationManager, ObservedAccessToken) {
        let mut manager = self
            .idp
            .block_on(AuthorizationManager::new(self.url.as_str()))
            .unwrap();
        let adapter = self.adapter();
        let observed = adapter.observed();
        observed.record(Some("at-0".to_owned()));
        manager.set_credential_store(adapter);
        (manager, observed)
    }

    /// Another process signs in again: the store holds `at-elsewhere` and `rt-elsewhere`, a refresh
    /// token the provider never issued.
    pub(crate) fn sign_in_elsewhere(&self) {
        let mut sign_in = unspent_sign_in(false);
        sign_in.token_response = serde_json::from_value(serde_json::json!({
            "access_token": "at-elsewhere",
            "token_type": "bearer",
            "expires_in": 3600,
            "refresh_token": "rt-elsewhere",
        }))
        .unwrap();
        self.idp.block_on(self.adapter().save(sign_in)).unwrap();
    }

    pub(crate) fn stored_refresh_token(&self) -> Option<String> {
        use oauth2::TokenResponse as _;
        self.idp
            .block_on(self.adapter().load())
            .unwrap()
            .and_then(|c| c.token_response)
            .and_then(|t| t.refresh_token().map(|r| r.secret().clone()))
    }
}
