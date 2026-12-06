//! Every call into rmcp's `AuthorizationManager` that can refresh a token, and the exchange of a
//! sign-in's authorization code, runs in a task of its own.
//!
//! rmcp's refresh sends the token request, then awaits its scope bookkeeping and the store save
//! before the rotated refresh token is kept. A caller that stops waiting in between drops that
//! token after the identity provider has already spent the old one, and the next refresh fails
//! with `invalid_grant`. A code exchange is the same: the code is spent once sent, and the sign-in
//! is lost unless its tokens are saved. A spawned task is not cancelled with its caller: the
//! refresh or exchange runs to its save, a refresh holding its refresh lock until then.
//!
//! The tasks run on a runtime of their own, not the caller's: each session runs on a runtime that
//! goes with the session, and would take the task with it. An orderly exit waits for them
//! ([`finish_at_exit`]).
//!
//! Discovery and the load from the store before a token request run there too ([`ready`]). The
//! manager's discovery and token requests share one connection pool, and a pooled connection is
//! served by the runtime that opened it: a token request on a connection a session opened dies
//! with the session, after the identity provider has spent what it sent.

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use oauth2::TokenResponse as _;
use rmcp::transport::auth::{AuthError, AuthorizationManager};
use tokio::sync::Mutex;

use crate::oauth::OauthReadiness;
use crate::origin_bound_client::ErrorTextScrub;

pub(crate) type SharedManager = Arc<Mutex<AuthorizationManager>>;

/// How long an orderly exit waits in all for token tasks that are still running.
pub const EXIT_WAIT: Duration = Duration::from_secs(5);

/// Made on first use and never shut down. `None` when it could not be built; the tasks then run on
/// the caller's runtime.
static RUNTIME: LazyLock<Option<tokio::runtime::Runtime>> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("mcp-token")
        .enable_all()
        .build()
        .inspect_err(|e| {
            tracing::warn!(
                error = %e,
                "MCP token tasks run on the caller's runtime: their own could not be started"
            );
        })
        .ok()
});

/// Token tasks started and not finished.
static RUNNING: parking_lot::Mutex<usize> = parking_lot::Mutex::new(0);
static FINISHED: parking_lot::Condvar = parking_lot::Condvar::new();

/// Counts one token task from before its spawn until its future is gone.
struct Running;

impl Running {
    fn start() -> Self {
        *RUNNING.lock() += 1;
        Self
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        *RUNNING.lock() -= 1;
        FINISHED.notify_all();
    }
}

/// Runs `op` on the locked manager in a spawned task that finishes even when the caller is dropped.
pub(crate) async fn run<T, F>(manager: &SharedManager, op: F) -> Result<T, AuthError>
where
    T: Send + 'static,
    F: for<'m> FnOnce(&'m mut AuthorizationManager) -> BoxFuture<'m, Result<T, AuthError>>
        + Send
        + 'static,
{
    let manager = Arc::clone(manager);
    let running = Running::start();
    let task = async move {
        let _running = running;
        let mut manager = manager.lock().await;
        op(&mut manager).await
    };
    match RUNTIME.as_ref() {
        Some(runtime) => runtime.spawn(task),
        None => tokio::spawn(task),
    }
    .await
    .map_err(|e| AuthError::InternalError(format!("OAuth token task failed: {e}")))?
}

/// Let the token refreshes and sign-in code exchanges of this process that are still running save
/// what they got, waiting at most [`EXIT_WAIT`] in all. Call on an orderly exit; it blocks the
/// calling thread, from any thread or runtime.
pub fn finish_at_exit() {
    wait_for_running(EXIT_WAIT);
}

/// Block until no token task is running, at most `bound`. `false` when one still was; it is given
/// up on.
pub(crate) fn wait_for_running(bound: Duration) -> bool {
    let deadline = Instant::now() + bound;
    let mut running = RUNNING.lock();
    while *running > 0 {
        if FINISHED.wait_until(&mut running, deadline).timed_out() {
            break;
        }
    }
    let left = *running;
    if left > 0 {
        tracing::warn!(
            left,
            waited_ms = bound.as_millis() as u64,
            "MCP token refreshes or sign-ins still running were given up on; the tokens they get \
             are not saved"
        );
    }
    left == 0
}

/// [`ensure_oauth_ready`](crate::oauth::ensure_oauth_ready) in a token task.
pub(crate) async fn ready(
    server_name: &str,
    manager: &SharedManager,
    scrub: &ErrorTextScrub,
) -> OauthReadiness {
    let server_name = server_name.to_owned();
    let scrub = scrub.clone();
    run(manager, move |m| {
        Box::pin(async move { Ok(crate::oauth::ensure_oauth_ready(&server_name, m, &scrub).await) })
    })
    .await
    .unwrap_or_else(|e| OauthReadiness {
        discovery: Err(e),
        hydrated: false,
    })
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

#[cfg(test)]
#[path = "token_task_tests.rs"]
pub(crate) mod tests;
