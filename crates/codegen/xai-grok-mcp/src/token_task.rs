//! Every call into rmcp's `AuthorizationManager` that can refresh a token, and the exchange of a
//! sign-in's authorization code, runs in a task of its own.
//!
//! rmcp's refresh sends the token request, then awaits its scope bookkeeping and the store save
//! before the rotated refresh token is kept. A caller that stops waiting in between drops that
//! token after the identity provider has already spent the old one, and the next refresh fails
//! with `invalid_grant`. A code exchange is the same: the code is spent once sent, and the sign-in
//! is lost unless its tokens are saved. A spawned task is not cancelled with its caller: the
//! refresh or exchange runs to its save, a refresh holding its refresh lock until then.

use std::sync::Arc;

use futures::future::BoxFuture;
use oauth2::TokenResponse as _;
use rmcp::transport::auth::{AuthError, AuthorizationManager};
use tokio::sync::Mutex;

pub(crate) type SharedManager = Arc<Mutex<AuthorizationManager>>;

/// Runs `op` on the locked manager in a spawned task that finishes even when the caller is dropped.
pub(crate) async fn run<T, F>(manager: &SharedManager, op: F) -> Result<T, AuthError>
where
    T: Send + 'static,
    F: for<'m> FnOnce(&'m mut AuthorizationManager) -> BoxFuture<'m, Result<T, AuthError>>
        + Send
        + 'static,
{
    let manager = Arc::clone(manager);
    tokio::spawn(async move {
        let mut manager = manager.lock().await;
        op(&mut manager).await
    })
    .await
    .map_err(|e| AuthError::InternalError(format!("OAuth token task failed: {e}")))?
}

/// The stored access token, refreshed first when it has expired or is about to.
pub(crate) async fn access_token(manager: &SharedManager) -> Result<String, AuthError> {
    run(manager, |m| Box::pin(m.get_access_token())).await
}

/// One refresh with the stored refresh token.
pub(crate) async fn refresh(manager: &SharedManager) -> Result<(), AuthError> {
    run(manager, |m| {
        Box::pin(async move { m.refresh_token().await.map(drop) })
    })
    .await
}

/// The access token of a refresh after the server rejected the current one. A refresh that cannot
/// help (no refresh token, or the provider rejected it) is `AuthorizationRequired`.
pub(crate) async fn refreshed_access_token(manager: &SharedManager) -> Result<String, AuthError> {
    run(manager, |m| {
        Box::pin(async move {
            match m.refresh_token().await {
                Ok(response) => Ok(response.access_token().secret().clone()),
                Err(AuthError::AuthorizationRequired | AuthError::TokenRefreshRejected(_)) => {
                    Err(AuthError::AuthorizationRequired)
                }
                Err(e) => Err(e),
            }
        })
    })
    .await
}
