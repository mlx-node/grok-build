//! Ambient session context for local per-session debug-log routing (`session` span with `session_id`).

use std::sync::Arc;

/// Ambient session context active for the duration of a session.
#[derive(Clone)]
pub struct TelemetryCtx {
    pub session_id: String,
    pub prompt_index: Arc<tokio::sync::Mutex<usize>>,
    /// Per-prompt correlation UUID. Set at turn start where `prompt_index` increments; `None` outside a prompt.
    pub prompt_id: Arc<parking_lot::Mutex<Option<String>>>,
}

impl TelemetryCtx {
    pub fn new(session_id: String, prompt_index: Arc<tokio::sync::Mutex<usize>>) -> Self {
        Self {
            session_id,
            prompt_index,
            prompt_id: Arc::new(parking_lot::Mutex::new(None)),
        }
    }
}

/// Rotate the per-prompt correlation UUID at turn start (where `prompt_index` increments). No-op outside a session ctx scope.
pub fn begin_prompt_id() {
    let _ = TELEMETRY_CTX.try_with(|c| {
        *c.prompt_id.lock() = Some(uuid::Uuid::new_v4().to_string());
    });
}

tokio::task_local! {
    static TELEMETRY_CTX: Arc<TelemetryCtx>;
}

/// The `session_id` field name the debug-log firehose router keys on.
/// `debug_log::SessionIdVisitor` stashes a `SessionId` extension on any span carrying this field; the span *name* plays no part in routing.
/// Shared so the `info_span!` here and the router in `debug_log` can't silently drift; a rename trips `session_span_exposes_router_field` below.
pub(crate) const SESSION_ID_FIELD: &str = "session_id";

/// Build the per-session tracing span the firehose router routes by.
/// The field name MUST be the literal `session_id` (tracing field names can't be a const); the test below pins it against [`SESSION_ID_FIELD`].
fn session_span(session_id: &str) -> tracing::Span {
    tracing::info_span!("session", session_id = %session_id)
}

/// Run `fut` with telemetry context active. Also sets the `session` `tracing` span for per-session debug-log routing.
pub async fn with_session_ctx<F: std::future::Future>(ctx: TelemetryCtx, fut: F) -> F::Output {
    use tracing::Instrument;
    let span = session_span(&ctx.session_id);
    TELEMETRY_CTX
        .scope(Arc::new(ctx), fut.instrument(span))
        .await
}

/// Clone the ambient ctx; `None` in a `spawn_local` child, whose task-locals are not inherited, so call this on the parent.
fn clone_current() -> Option<TelemetryCtx> {
    TELEMETRY_CTX.try_with(|c| (**c).clone()).ok()
}

/// `spawn_local` `fut` with the caller's [`TelemetryCtx`] re-entered in the child, preserving the `session` tracing span and per-session debug-log routing.
pub fn spawn_local_in_session_ctx<F>(fut: F) -> tokio::task::JoinHandle<F::Output>
where
    F: std::future::Future + 'static,
    F::Output: 'static,
{
    let ctx = clone_current();
    tokio::task::spawn_local(async move {
        match ctx {
            Some(ctx) => with_session_ctx(ctx, fut).await,
            None => fut.await,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CtxSnapshot {
        session_id: String,
        turn_number: Option<u32>,
        prompt_id: Option<String>,
    }

    fn current_ctx_snapshot() -> Option<CtxSnapshot> {
        TELEMETRY_CTX
            .try_with(|c| CtxSnapshot {
                session_id: c.session_id.clone(),
                turn_number: c.prompt_index.try_lock().map(|g| *g as u32).ok(),
                prompt_id: c.prompt_id.lock().clone(),
            })
            .ok()
    }

    /// The debug-log firehose router (`debug_log`) finds the session span by its `session_id` field (not by name).
    /// That field name is a literal in `session_span` (tracing field names can't be a const), so pin it against the shared const here.
    /// A rename of either breaks this test instead of silently degrading routing to the per-pid fallback.
    #[test]
    fn session_span_exposes_router_field() {
        // A bare registry enables every callsite, so the span has live metadata.
        let subscriber = tracing_subscriber::registry();
        tracing::subscriber::with_default(subscriber, || {
            let span = session_span("test-id");
            let meta = span
                .metadata()
                .expect("session span must have metadata under an enabling subscriber");
            assert!(
                meta.fields().field(SESSION_ID_FIELD).is_some(),
                "session span must expose `{SESSION_ID_FIELD}` for debug-log routing",
            );
        });
    }

    #[tokio::test(flavor = "current_thread")]
    async fn spawn_local_in_session_ctx_reenters_parent_ctx() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let ctx = TelemetryCtx::new(
                    "sess-inherit".into(),
                    Arc::new(tokio::sync::Mutex::new(7usize)),
                );
                with_session_ctx(ctx, async {
                    begin_prompt_id();
                    let parent_prompt = current_ctx_snapshot().expect("parent ctx").prompt_id;
                    assert!(parent_prompt.is_some());
                    let child = spawn_local_in_session_ctx(async {
                        current_ctx_snapshot().expect("child re-enters ctx")
                    })
                    .await
                    .expect("join");
                    assert_eq!(child.session_id, "sess-inherit");
                    assert_eq!(child.turn_number, Some(7));
                    assert_eq!(child.prompt_id, parent_prompt);
                })
                .await;
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn spawn_local_in_session_ctx_is_noop_outside_ctx() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let seen = spawn_local_in_session_ctx(async { current_ctx_snapshot().is_some() })
                    .await
                    .expect("join");
                assert!(!seen, "helper must not invent a ctx");
            })
            .await;
    }
}
