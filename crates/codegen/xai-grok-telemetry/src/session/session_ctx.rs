//! Ambient session context for local per-session debug-log routing (`session` span with `session_id`)
//! and no-op telemetry event stubs.

use std::sync::Arc;

use serde::Serialize;

use crate::events::TelemetryEvent;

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

/// Snapshot of the ambient ctx.
pub(crate) struct ExternalCtxSnapshot {
    pub session_id: String,
    pub turn_number: Option<u32>,
    pub prompt_id: Option<String>,
}

/// Rotate the per-prompt correlation UUID at turn start (where `prompt_index` increments). No-op outside a session ctx scope.
pub fn begin_prompt_id() {
    let _ = TELEMETRY_CTX.try_with(|c| {
        *c.prompt_id.lock() = Some(uuid::Uuid::new_v4().to_string());
    });
}

/// Snapshot the task-local ctx (if any).
pub(crate) fn external_ctx_snapshot() -> Option<ExternalCtxSnapshot> {
    TELEMETRY_CTX
        .try_with(|c| ExternalCtxSnapshot {
            session_id: c.session_id.clone(),
            turn_number: c.prompt_index.try_lock().map(|g| *g as u32).ok(),
            prompt_id: c.prompt_id.lock().clone(),
        })
        .ok()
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

/// Selects the analytics event-name prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumCount)]
pub enum EmitterOrigin {
    /// `xai-grok-shell` (and the pager/TUI that emit through it).
    Shell,
    /// `xai-grok-workspace` (remote sampler / workspace server).
    Workspace,
}

impl EmitterOrigin {
    pub const ALL: [EmitterOrigin; 2] = [EmitterOrigin::Shell, EmitterOrigin::Workspace];

    pub fn event_prefix(self) -> &'static str {
        match self {
            EmitterOrigin::Shell => "grok-shell-",
            EmitterOrigin::Workspace => "grok-workspace-",
        }
    }
}

const _: () = assert!(EmitterOrigin::ALL.len() == <EmitterOrigin as strum::EnumCount>::COUNT);

/// No-op product analytics event emitter.
pub fn log_event<T: TelemetryEvent>(_data: T) {}

/// No-op awaited product analytics event emitter.
pub async fn log_event_now<T: TelemetryEvent>(_data: T) {}

/// No-op dual event emitter.
pub fn log_event_dual<T: TelemetryEvent>(_internal_enabled: bool, _data: T) {}

/// No-op session lifecycle event emitter.
pub fn log_session_event<T: TelemetryEvent>(_data: T) {}

/// No-op origin-tagged session lifecycle event emitter.
pub fn log_session_event_with_origin<T: TelemetryEvent>(_origin: EmitterOrigin, _data: T) {}

/// No-op event emitter.
pub fn emit_event<T: Serialize + Send + 'static>(_event_suffix: impl Into<String>, _data: T) {}

/// No-op awaited event emitter.
pub async fn emit_event_now<T: Serialize + Send + 'static>(
    _event_suffix: impl Into<String>,
    _data: T,
) {
}

/// No-op origin-tagged event emitter.
pub fn emit_event_with_origin<T: Serialize + Send + 'static>(
    _origin: EmitterOrigin,
    _event_suffix: impl Into<String>,
    _data: T,
) {
}

/// No-op awaited origin-tagged event emitter.
pub async fn emit_event_with_origin_now<T: Serialize + Send + 'static>(
    _origin: EmitterOrigin,
    _event_suffix: impl Into<String>,
    _data: T,
) {
}

/// Drain bound for one-shot CLI commands.
pub const CLI_DRAIN: std::time::Duration = std::time::Duration::from_secs(5);

pub(crate) fn drains_at_session_exit(entrypoint: Option<crate::process_info::Entrypoint>) -> bool {
    use crate::process_info::Entrypoint;
    matches!(
        entrypoint,
        None | Some(Entrypoint::Headless | Entrypoint::Cli)
    )
}

pub async fn drain_at_session_exit() {}

pub async fn drain_at_process_exit() {}

pub async fn drain_pending(_timeout: std::time::Duration) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_shot_flows_drain_at_session_exit() {
        use crate::process_info::Entrypoint;
        use crate::session_ctx::drains_at_session_exit;
        assert!(drains_at_session_exit(None), "undeclared stays fail-open");
        assert!(drains_at_session_exit(Some(Entrypoint::Headless)));
        assert!(drains_at_session_exit(Some(Entrypoint::Cli)));
        for outlives in [
            Entrypoint::Embedded,
            Entrypoint::Pager,
            Entrypoint::Leader,
            Entrypoint::Workspace,
        ] {
            assert!(
                !drains_at_session_exit(Some(outlives)),
                "{outlives:?} outlives its sessions and must not block teardown"
            );
        }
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

    #[tokio::test]
    async fn drain_pending_is_instant_noop() {
        assert!(drain_pending(std::time::Duration::from_secs(1)).await);
    }

    #[test]
    fn emit_event_with_origin_is_noop_without_runtime() {
        assert!(tokio::runtime::Handle::try_current().is_err());
        emit_event_with_origin(EmitterOrigin::Shell, "regression-no-runtime", ());
    }

    #[test]
    fn event_prefix_is_stable_per_origin() {
        assert_eq!(EmitterOrigin::Shell.event_prefix(), "grok-shell-");
        assert_eq!(EmitterOrigin::Workspace.event_prefix(), "grok-workspace-");
    }

    #[test]
    fn shell_origin_event_name_matches_legacy_format() {
        let suffix = "trace_upload_attempted";
        let rerouted = format!("{}{}", EmitterOrigin::Shell.event_prefix(), suffix);
        let legacy = format!("grok-shell-{suffix}");
        assert_eq!(rerouted, legacy);
    }

    #[test]
    fn workspace_origin_event_name_uses_workspace_prefix() {
        let name = format!("{}turn", EmitterOrigin::Workspace.event_prefix());
        assert_eq!(name, "grok-workspace-turn");
    }

    #[test]
    fn all_covers_every_origin_with_distinct_nonempty_prefixes() {
        assert!(EmitterOrigin::ALL.contains(&EmitterOrigin::Shell));
        assert!(EmitterOrigin::ALL.contains(&EmitterOrigin::Workspace));
        assert_eq!(
            EmitterOrigin::ALL.len(),
            <EmitterOrigin as strum::EnumCount>::COUNT,
            "ALL must list every EmitterOrigin variant",
        );

        let mut prefixes: Vec<&str> = EmitterOrigin::ALL
            .iter()
            .map(|o| o.event_prefix())
            .collect();
        assert!(
            prefixes.iter().all(|p| !p.is_empty()),
            "every origin must have a non-empty prefix",
        );
        let total = prefixes.len();
        prefixes.sort_unstable();
        prefixes.dedup();
        assert_eq!(
            prefixes.len(),
            total,
            "every origin must yield a distinct prefix",
        );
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
                    let parent_prompt = external_ctx_snapshot().expect("parent ctx").prompt_id;
                    assert!(parent_prompt.is_some());
                    let child = spawn_local_in_session_ctx(async {
                        external_ctx_snapshot().expect("child re-enters ctx")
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
                let seen = spawn_local_in_session_ctx(async { external_ctx_snapshot().is_some() })
                    .await
                    .expect("join");
                assert!(!seen, "helper must not invent a ctx");
            })
            .await;
    }
}
