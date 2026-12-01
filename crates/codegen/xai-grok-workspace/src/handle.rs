//! [`WorkspaceHandle`] -- public handle to a workspace instance.

use crate::capability::CapabilityMode;
use crate::config::{
    AgentSessionConfig, DEFAULT_EVENT_BUFFER_CAPACITY, HookSourceConfig, WorkspaceConfig,
};
use crate::error::{WorkspaceError, WorkspaceResult};
use crate::identity::WorkspaceIdentity;
use crate::session::swap_policy::record_toolset_swap;
use crate::session::tool_config::resolve_session_toolset;
use crate::session::{WorkspaceSession, WorkspaceShared};
use prometheus::{
    HistogramVec, IntCounterVec, register_histogram_vec, register_int_counter_vec,
};
use std::path::PathBuf;
use std::sync::Arc;
use xai_grok_session_events::types::CancellationCategory;
use xai_grok_session_events::{Event, SessionRelationship, TurnOutcomeLabel};
use xai_hunk_tracker::{HunkTrackerActor, HunkTrackerHandle, TrackingMode};
use xai_tool_protocol::turn_hook::TurnHookOutcome;

/// Per-domain checkpoint captures, by domain and turn outcome.
pub(crate) static REWIND_CHECKPOINT_CAPTURE_TOTAL: std::sync::LazyLock<IntCounterVec> =
    std::sync::LazyLock::new(|| {
        register_int_counter_vec!(
            "grok_workspace_rewind_checkpoint_capture_total",
            "Total rewind-checkpoint domain captures",
            &["domain", "outcome"]
        )
        .unwrap()
    });

/// Checkpoint finalizes, by turn outcome.
pub(crate) static REWIND_CHECKPOINT_FINALIZE_TOTAL: std::sync::LazyLock<IntCounterVec> =
    std::sync::LazyLock::new(|| {
        register_int_counter_vec!(
            "grok_workspace_rewind_checkpoint_finalize_total",
            "Total rewind-checkpoint finalizes",
            &["outcome"]
        )
        .unwrap()
    });

/// Per-domain restores (the user-initiated `rewind_to` path), by domain and result.
pub(crate) static REWIND_RESTORE_TOTAL: std::sync::LazyLock<IntCounterVec> =
    std::sync::LazyLock::new(|| {
        register_int_counter_vec!(
            "grok_workspace_rewind_restore_total",
            "Total rewind-checkpoint domain restores",
            &["domain", "result"]
        )
        .unwrap()
    });

/// Duration of per-domain capture operations.
pub(crate) static REWIND_CHECKPOINT_DURATION: std::sync::LazyLock<HistogramVec> =
    std::sync::LazyLock::new(|| {
        register_histogram_vec!(
            "grok_workspace_rewind_checkpoint_duration_seconds",
            "Duration of rewind-checkpoint per-domain capture operations",
            &["domain"],
            vec![0.001, 0.005, 0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0]
        )
        .unwrap()
    });

/// Correctness canary: non-`Completed` `after_turn` boundaries that produced a rewind finalize.
/// Stays 0 unless `workspace_rewind_all_outcomes` is on.
pub(crate) static REWIND_NON_COMPLETED_FINALIZE_TOTAL: std::sync::LazyLock<IntCounterVec> =
    std::sync::LazyLock::new(|| {
        register_int_counter_vec!(
            "grok_workspace_rewind_non_completed_finalize_total",
            "Non-Completed after_turn boundaries that produced a rewind finalize",
            &["outcome"]
        )
        .unwrap()
    });

/// `domain` label for the rewind metrics.
/// Typed so the closed fs/hunk/git vocabulary can't be mistyped at a call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::AsRefStr, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub(crate) enum RewindDomain {
    Fs,
    Hunk,
    Git,
}

/// Map a turn outcome to a stable, bounded `outcome` metric label.
/// The catch-all keeps label cardinality bounded (`TurnHookOutcome` is `#[non_exhaustive]`).
pub(crate) fn rewind_outcome_label(outcome: TurnHookOutcome) -> &'static str {
    match outcome {
        TurnHookOutcome::Completed => "completed",
        TurnHookOutcome::Cancelled => "cancelled",
        TurnHookOutcome::Error => "error",
        _ => "other",
    }
}

/// Map a restore result to its `result` metric label.
pub(crate) fn rewind_result_label(success: bool) -> &'static str {
    if success { "success" } else { "failure" }
}

/// Record a per-domain checkpoint capture, labeled by turn outcome.
pub(crate) fn record_rewind_capture(domain: RewindDomain, outcome: TurnHookOutcome) {
    REWIND_CHECKPOINT_CAPTURE_TOTAL
        .with_label_values(&[domain.as_ref(), rewind_outcome_label(outcome)])
        .inc();
}

/// Observe how long a per-domain capture operation took (seconds).
pub(crate) fn observe_rewind_capture_duration(domain: RewindDomain, seconds: f64) {
    REWIND_CHECKPOINT_DURATION
        .with_label_values(&[domain.as_ref()])
        .observe(seconds);
}

/// Record a per-domain restore, labeled by result (success/failure).
pub(crate) fn record_rewind_restore(domain: RewindDomain, success: bool) {
    REWIND_RESTORE_TOTAL
        .with_label_values(&[domain.as_ref(), rewind_result_label(success)])
        .inc();
}

/// Record the metrics common to every finalize: the FS-domain capture and finalize counters (both by `outcome`) and the FS capture duration.
/// Shared by the finalize paths so they can't drift.
pub(crate) fn record_fs_finalize(outcome: TurnHookOutcome, fs_capture_seconds: f64) {
    observe_rewind_capture_duration(RewindDomain::Fs, fs_capture_seconds);
    record_rewind_capture(RewindDomain::Fs, outcome);
    REWIND_CHECKPOINT_FINALIZE_TOTAL
        .with_label_values(&[rewind_outcome_label(outcome)])
        .inc();
}

/// Record the correctness canary: a non-`Completed` `after_turn` boundary that produced a finalize.
pub(crate) fn record_non_completed_finalize_canary(outcome: TurnHookOutcome) {
    REWIND_NON_COMPLETED_FINALIZE_TOTAL
        .with_label_values(&[rewind_outcome_label(outcome)])
        .inc();
}

/// Zero-init this module's metric families. See [`crate::init_metrics`].
pub(crate) fn init_metrics() {
    for domain in [RewindDomain::Fs, RewindDomain::Hunk, RewindDomain::Git] {
        for outcome in ["completed", "cancelled", "error", "other"] {
            REWIND_CHECKPOINT_CAPTURE_TOTAL
                .with_label_values(&[domain.as_ref(), outcome])
                .inc_by(0);
        }
        for result in ["success", "failure"] {
            REWIND_RESTORE_TOTAL
                .with_label_values(&[domain.as_ref(), result])
                .inc_by(0);
        }
        let _ = REWIND_CHECKPOINT_DURATION.with_label_values(&[domain.as_ref()]);
    }
    for outcome in ["completed", "cancelled", "error", "other"] {
        REWIND_CHECKPOINT_FINALIZE_TOTAL
            .with_label_values(&[outcome])
            .inc_by(0);
        REWIND_NON_COMPLETED_FINALIZE_TOTAL
            .with_label_values(&[outcome])
            .inc_by(0);
    }
}

/// Owns the shared state (sessions, tool config, event bus) and creates, forks, and drops sessions.
#[derive(Clone)]
pub struct WorkspaceHandle {
    pub(crate) shared: Arc<WorkspaceShared>,
}

impl WorkspaceHandle {
    /// Construct a handle with zero sessions. Sessions are created explicitly via [`Self::create_session`] or [`Self::fork_session`].
    pub fn new(config: WorkspaceConfig) -> WorkspaceResult<Self> {
        Self::build(
            config,
            ephemeral_workspace_home(),
            events_enabled(),
            rewind_all_outcomes_from_env(),
            WorkspaceIdentity::default(),
        )
    }

    fn build(
        config: WorkspaceConfig,
        workspace_home: std::path::PathBuf,
        events_enabled: bool,
        workspace_rewind_all_outcomes: bool,
        identity: WorkspaceIdentity,
    ) -> WorkspaceResult<Self> {
        let sessions = std::collections::HashMap::new();
        let capacity = if config.event_buffer_capacity == 0 {
            DEFAULT_EVENT_BUFFER_CAPACITY
        } else {
            config.event_buffer_capacity
        };
        let (events, _drop_rx) = tokio::sync::broadcast::channel(capacity);
        let (hook_registry, hook_load_errors) = {
            use xai_grok_hooks::discovery::{HookSource, load_hooks_from_sources};
            let global_refs: Vec<HookSource<'_>> = config
                .hook_global_sources
                .iter()
                .map(HookSourceConfig::as_hook_source)
                .collect();
            let project_refs: Vec<HookSource<'_>> = config
                .hook_project_sources
                .iter()
                .map(HookSourceConfig::as_hook_source)
                .collect();
            let (registry, errors) = load_hooks_from_sources(&global_refs, &project_refs);
            for err in &errors {
                tracing::warn!(error = %err, "hook discovery error (non-fatal)");
            }
            tracing::info!(
                hook_count = registry.len(),
                error_count = errors.len(),
                "hook discovery complete"
            );
            (registry, errors)
        };
        let lsp: Option<Arc<dyn xai_grok_tools::implementations::lsp::LspBackend>> = {
            let sourced =
                xai_grok_tools::implementations::lsp::config::load_servers_with_plugins_sourced(
                    &config.root_cwd,
                    &[],
                    &[],
                    &[],
                    &[],
                );
            let servers =
                xai_grok_tools::implementations::lsp::config::filter_project_lsp_when_untrusted(
                    sourced,
                    config.project_lsp_trusted,
                );
            if servers.is_empty() {
                None
            } else {
                use xai_grok_tools::implementations::lsp::{
                    LspBackend, LspBackendAdapter, LspManager,
                };
                let mgr = Arc::new(tokio::sync::Mutex::new(LspManager::new(
                    servers,
                    config.root_cwd.clone(),
                    true,
                    xai_grok_tools::notification::ToolNotificationHandle::noop(),
                )));
                let adapter = Arc::new(LspBackendAdapter::new(mgr));
                adapter.ensure_started_background();
                Some(adapter)
            }
        };
        let session_event_writers: Arc<
            dashmap::DashMap<String, xai_grok_session_events::EventWriter>,
        > = Arc::new(dashmap::DashMap::new());
        let activity_tracker = Arc::new(crate::activity::ActivityTracker::new());
        activity_tracker.set_event_writers(session_event_writers.clone());
        let shared = WorkspaceShared {
            default_tool_config: config.default_tool_config,
            confine_fs_to_workspace_root: config.confine_fs_to_workspace_root,
            root_cwd: config.root_cwd.clone(),
            sessions: parking_lot::RwLock::new(sessions),
            session_factory: config.session_factory,
            events,
            respect_gitignore: config.respect_gitignore,
            memory_config: config.memory_config,
            hook_registry: Arc::new(parking_lot::RwLock::new(hook_registry)),
            hook_load_errors,
            skills_config: config.skills_config,
            plugin_discovery_config: config.plugin_discovery_config,
            client_ext_sink: arc_swap::ArcSwap::new(Arc::new(None)),
            activity_tracker,
            identity,
            fuzzy_searches: Arc::new(tokio::sync::Mutex::new(
                crate::file_system::FuzzySearchManager::new(std::time::Duration::from_secs(300)),
            )),
            lsp,
            workspace_rewind_all_outcomes,
            workspace_home,
            events_enabled,
            session_event_writers,
        };
        Ok(Self {
            shared: Arc::new(shared),
        })
    }

    #[allow(dead_code)]
    pub fn shared(&self) -> &Arc<WorkspaceShared> {
        &self.shared
    }

    pub fn activity_tracker(&self) -> &std::sync::Arc<crate::activity::ActivityTracker> {
        &self.shared.activity_tracker
    }

    pub(crate) fn root_cwd(&self) -> crate::error::WorkspaceResult<PathBuf> {
        Ok(self.shared.root_cwd.clone())
    }

    /// Create a new top-level session from the workspace's default config. Unlike [`fork_session`](Self::fork_session), this does not inherit from a parent.
    pub fn create_session(
        &self,
        session_id: impl Into<String>,
    ) -> WorkspaceResult<Arc<WorkspaceSession>> {
        self.create_session_with_cwd(session_id, None)
    }

    /// Create a session with an optional CWD override, using the workspace default toolset and `CapabilityMode::All`.
    pub fn create_session_with_cwd(
        &self,
        session_id: impl Into<String>,
        cwd: Option<std::path::PathBuf>,
    ) -> WorkspaceResult<Arc<WorkspaceSession>> {
        self.create_session_with_config(session_id, cwd, None, CapabilityMode::All, None)
    }

    /// Create a session with an optional CWD override, per-session toolset, and capability mode.
    /// `tool_config: None` uses the default.
    pub fn create_session_with_config(
        &self,
        session_id: impl Into<String>,
        cwd: Option<std::path::PathBuf>,
        tool_config: Option<xai_grok_tools::registry::types::ToolServerConfig>,
        capability: CapabilityMode,
        viewer_ctx: Option<xai_tool_runtime::WorkspaceViewerContext>,
    ) -> WorkspaceResult<Arc<WorkspaceSession>> {
        self.create_session_with_config_and_env(
            session_id,
            cwd,
            tool_config,
            capability,
            viewer_ctx,
            std::collections::HashMap::new(),
        )
    }

    /// [`Self::create_session_with_config`] with an explicit session shell env. Fixed for the session's lifetime.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_session_with_config_and_env(
        &self,
        session_id: impl Into<String>,
        cwd: Option<std::path::PathBuf>,
        tool_config: Option<xai_grok_tools::registry::types::ToolServerConfig>,
        capability: CapabilityMode,
        viewer_ctx: Option<xai_tool_runtime::WorkspaceViewerContext>,
        session_env: std::collections::HashMap<String, String>,
    ) -> WorkspaceResult<Arc<WorkspaceSession>> {
        let session_id = session_id.into();
        let session_cwd = cwd.unwrap_or_else(|| self.shared.root_cwd.clone());
        let (hunk_event_tx, _hunk_event_rx) = tokio::sync::mpsc::unbounded_channel();
        let hunk_cancel = tokio_util::sync::CancellationToken::new();
        let hunk_tracker = HunkTrackerActor::spawn(
            session_id.clone(),
            session_cwd.clone(),
            hunk_event_tx,
            TrackingMode::AllDirty,
            hunk_cancel.clone(),
        );
        let result = self.create_session_with_tracker_inner(
            session_id,
            session_cwd,
            hunk_tracker,
            Some(hunk_cancel.clone()),
            tool_config,
            capability,
            viewer_ctx,
            session_env,
        );
        if result.is_err() {
            hunk_cancel.cancel();
        }
        result
    }

    /// Create a session that reuses an existing hunk tracker (already rooted at `cwd`) instead of spawning a new one.
    /// The workspace session and the agent then share a single per-session tracker. `tool_config: None` uses the default.
    pub fn create_session_with_tracker(
        &self,
        session_id: impl Into<String>,
        cwd: std::path::PathBuf,
        hunk_tracker: HunkTrackerHandle,
        tool_config: Option<xai_grok_tools::registry::types::ToolServerConfig>,
        capability: CapabilityMode,
    ) -> WorkspaceResult<Arc<WorkspaceSession>> {
        self.create_session_with_tracker_and_viewer_ctx(
            session_id,
            cwd,
            hunk_tracker,
            tool_config,
            capability,
            None,
        )
    }

    /// Variant of [`create_session_with_tracker`](Self::create_session_with_tracker) that carries a session viewer context.
    /// The tracker is externally owned, so the session stores no cancel token for it.
    pub fn create_session_with_tracker_and_viewer_ctx(
        &self,
        session_id: impl Into<String>,
        cwd: std::path::PathBuf,
        hunk_tracker: HunkTrackerHandle,
        tool_config: Option<xai_grok_tools::registry::types::ToolServerConfig>,
        capability: CapabilityMode,
        viewer_ctx: Option<xai_tool_runtime::WorkspaceViewerContext>,
    ) -> WorkspaceResult<Arc<WorkspaceSession>> {
        self.create_session_with_tracker_inner(
            session_id,
            cwd,
            hunk_tracker,
            None,
            tool_config,
            capability,
            viewer_ctx,
            std::collections::HashMap::new(),
        )
    }

    /// Shared creation body.
    /// `hunk_tracker_cancel` is `Some` only for workspace-spawned trackers, whose actor lifetime the session then owns.
    /// Externally owned trackers pass `None`.
    #[allow(clippy::too_many_arguments)]
    fn create_session_with_tracker_inner(
        &self,
        session_id: impl Into<String>,
        cwd: std::path::PathBuf,
        hunk_tracker: HunkTrackerHandle,
        hunk_tracker_cancel: Option<tokio_util::sync::CancellationToken>,
        tool_config: Option<xai_grok_tools::registry::types::ToolServerConfig>,
        capability: CapabilityMode,
        viewer_ctx: Option<xai_tool_runtime::WorkspaceViewerContext>,
        session_env: std::collections::HashMap<String, String>,
    ) -> WorkspaceResult<Arc<WorkspaceSession>> {
        let session_id = session_id.into();
        if session_id.is_empty() {
            return Err(WorkspaceError::EmptyAgentId);
        }
        {
            let sessions = self.shared.sessions.read();
            if self.shared.activity_tracker.is_draining() {
                return Err(WorkspaceError::ShuttingDown);
            }
            if sessions.contains_key(&session_id) {
                return Err(WorkspaceError::SessionAlreadyExists(session_id));
            }
        }
        let session_env = Arc::new(session_env);
        let config = tool_config.unwrap_or_else(|| self.shared.default_tool_config.clone());
        let (effective, toolset, terminal_backend) = resolve_session_toolset(
            config,
            capability,
            &[],
            &[],
            cwd.clone(),
            session_env.clone(),
            &session_id,
            self.shared.session_factory.as_ref(),
            self.shared.lsp.clone(),
            viewer_ctx.clone(),
            None,
        )?;
        let session = Arc::new(WorkspaceSession::new(
            session_id.clone(),
            cwd,
            session_env,
            capability,
            0,
            u32::MAX,
            Arc::new(effective),
            toolset,
            terminal_backend,
            hunk_tracker,
            hunk_tracker_cancel,
            viewer_ctx,
        ));
        self.insert_session_guarded(&session)?;
        tracing::info!(session_id = %session.session_id(), "create_session: new session created");
        record_toolset_swap(
            &self.shared.activity_tracker,
            "create",
            session.session_id(),
        );
        Ok(session)
    }

    /// Insert under the session map's write lock; rejection tears down what resolve spawned.
    fn insert_session_guarded(&self, session: &Arc<WorkspaceSession>) -> WorkspaceResult<()> {
        let rejection = {
            let mut sessions = self.shared.sessions.write();
            if self.shared.activity_tracker.is_draining() {
                Some(WorkspaceError::ShuttingDown)
            } else if sessions.contains_key(session.session_id()) {
                Some(WorkspaceError::SessionAlreadyExists(
                    session.session_id().to_owned(),
                ))
            } else {
                sessions.insert(session.session_id().to_owned(), Arc::clone(session));
                None
            }
        };
        if let Some(err) = rejection {
            session.cancel_hunk_tracker();
            session.shutdown_terminal_backend();
            return Err(err);
        }
        Ok(())
    }

    pub async fn on_before_turn(
        &self,
        session_id: &str,
        payload: &xai_tool_protocol::turn_hook::BeforeTurnPayload,
    ) {
        self.sync_session_yolo_mode(session_id, payload.yolo_mode);
        self.on_turn_boundary(
            session_id,
            crate::session::checkpoint::TurnBoundary::turn_start(payload.turn_number),
        )
        .await;
        tracing::debug!(
            session = %session_id,
            turn = payload.turn_number,
            model = %payload.model_id,
            "workspace: before_turn processed"
        );
        self.shared
            .session_event_writer(session_id)
            .emit(Event::TurnStarted {
                session_id: session_id.to_owned(),
                turn_number: payload.turn_number,
                model_id: payload.model_id.clone(),
                yolo_mode: payload.yolo_mode,
                conversation_message_count: payload.conversation_message_count,
                session_relationship: decode_session_relationship(&payload.session_relationship),
                schema_version: payload.schema_version.clone(),
                redirect_kind: None,
            });
    }

    /// Fire-and-forget `after_turn` hook path: runs turn-end checkpointing, event emission, and local tool-state flush.
    pub async fn on_after_turn(
        &self,
        session_id: &str,
        payload: &xai_tool_protocol::turn_hook::AfterTurnPayload,
    ) {
        self.on_turn_boundary(
            session_id,
            crate::session::checkpoint::TurnBoundary::turn_end(
                payload.turn_number,
                payload.duration_ms,
                payload.outcome,
                payload.written_repo_paths.clone(),
            ),
        )
        .await;
        tracing::debug!(
            session = %session_id,
            turn = payload.turn_number,
            outcome = ?payload.outcome,
            "workspace: after_turn processed"
        );
        self.shared
            .session_event_writer(session_id)
            .emit(Event::TurnEnded {
                outcome: turn_outcome_label(payload.outcome),
                cancellation_category: decode_cancellation_category(
                    payload.cancellation_category.as_deref(),
                ),
                cancellation_context: payload.cancellation_context.clone(),
            });
        self.flush_tool_state(session_id, payload.turn_number);
    }

    /// Sync a before-turn hook's YOLO state into the session, emitting `YoloToggled` on transitions.
    /// No-op for unknown sessions.
    fn sync_session_yolo_mode(&self, session_id: &str, yolo_mode: bool) {
        let Some(session) = self.session(session_id) else {
            return;
        };
        let was = session.yolo_mode();
        if was != yolo_mode {
            tracing::info!(
                session = %session_id,
                from = was,
                to = yolo_mode,
                "workspace: yolo_mode changed via before-turn hook"
            );
            session.set_yolo_mode(yolo_mode);
            self.on_yolo_toggled(session_id, yolo_mode);
        }
    }

    /// Flush the session's local tool-state persistence on turn end.
    fn flush_tool_state(&self, session_id: &str, turn_number: u64) {
        if !crate::session::tool_config::tool_state_enabled() {
            return;
        }
        let Some(session) = self.session(session_id) else {
            return;
        };
        let session_id = session_id.to_owned();
        tokio::spawn(async move {
            let toolset = session.toolset();
            if toolset.save_and_flush_persistence().await.is_none() {
                tracing::debug!(
                    session_id = %session_id,
                    turn_number,
                    "workspace: local tool_state flush skipped — session has no state directory"
                );
            }
        });
    }

    /// Bookkeeping for a cancelled in-flight tool call: marks it as completed in the activity tracker.
    pub fn cancel_tool_call(&self, session_id: &str, call_id: &str) {
        self.shared.activity_tracker.tool_call_completed(
            call_id,
            Some(session_id),
            xai_grok_session_events::ToolOutcome::Cancelled,
        );
        tracing::info!(%session_id, %call_id, "cancel_tool_call: marked as completed");
    }

    /// Cancel all in-flight tool calls for a session.
    pub fn cancel_all_tool_calls(&self, session_id: &str) {
        let count = self
            .shared
            .activity_tracker
            .cancel_all_session_calls(session_id);
        tracing::info!(%session_id, count, "cancel_all_tool_calls: marked all as completed");
    }

    /// Clean up workspace state for a session that has ended.
    pub fn on_session_ended(&self, session_id: &str) {
        self.shared.activity_tracker.session_ended(session_id);
        self.shared.session_event_writers.remove(session_id);
        tracing::info!(%session_id, "session_ended cleanup completed");
    }

    /// Record a YOLO / always-approve mode toggle into the session's `events.jsonl`.
    pub fn on_yolo_toggled(&self, session_id: &str, enabled: bool) {
        self.shared
            .session_event_writer(session_id)
            .emit(Event::YoloToggled { enabled });
        tracing::debug!(%session_id, enabled, "workspace: yolo toggle recorded");
    }

    /// Record an MCP server enable/disable toggle into the session's `events.jsonl`.
    /// A no-op when events recording is disabled.
    pub fn on_mcp_server_toggled(&self, session_id: &str, server_name: &str, enabled: bool) {
        self.shared
            .session_event_writer(session_id)
            .emit(Event::McpServerToggled {
                server_name: server_name.to_owned(),
                enabled,
            });
        tracing::debug!(%session_id, %server_name, enabled, "workspace: mcp toggle recorded");
    }

    /// Returns a cloned snapshot of the hook registry, disconnected from the workspace's live state. The returned clone is not affected by subsequent mutations.
    pub fn hook_registry(&self) -> xai_grok_hooks::discovery::HookRegistry {
        self.shared.hook_registry.read().clone()
    }

    /// Non-fatal errors from the initial hook discovery pass at workspace construction time.
    /// Not updated on mid-session hook mutations.
    pub fn hook_load_errors(&self) -> &[xai_grok_hooks::error::HookError] {
        &self.shared.hook_load_errors
    }

    /// Canonicalize the workspace root directory.
    /// Called once per batch and passed to `resolve_service_path` for each file.
    pub(crate) async fn canonical_root(&self) -> WorkspaceResult<PathBuf> {
        Self::canonicalize_root_dir(&self.root_cwd()?).await
    }

    /// Canonicalize a confinement root directory.
    async fn canonicalize_root_dir(root: &std::path::Path) -> WorkspaceResult<PathBuf> {
        #[allow(clippy::disallowed_methods)]
        let canonical = tokio::fs::canonicalize(root).await.map_err(|e| {
            WorkspaceError::HubError(format!("failed to canonicalize workspace root: {e}"))
        })?;
        Ok(dunce::simplified(&canonical).to_path_buf())
    }

    /// Resolve a caller-provided path safely. Accepts a path relative to the workspace root, or an absolute path that resolves within the root.
    /// Either form is confined to the root (paths that escape are rejected).
    pub(crate) async fn resolve_service_path(
        &self,
        req_path: &str,
        canonical_root: &std::path::Path,
    ) -> WorkspaceResult<PathBuf> {
        let root = self.root_cwd()?;
        Self::resolve_path_within_root(req_path, &root, canonical_root).await
    }

    /// Resolve a caller-provided path against an explicit base and confine it there. If a symlink is created between resolution and I/O, containment is not guaranteed.
    pub(crate) async fn resolve_path_within_root(
        req_path: &str,
        root: &std::path::Path,
        canonical_root: &std::path::Path,
    ) -> WorkspaceResult<PathBuf> {
        use std::path::{Component, Path};
        if req_path.is_empty() {
            return Err(WorkspaceError::HubError("empty path not allowed".into()));
        }
        let path = Path::new(req_path);
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        };
        let mut components = Vec::new();
        for component in joined.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    if !components.is_empty()
                        && !matches!(components.last(), Some(Component::RootDir))
                    {
                        components.pop();
                    }
                }
                c => components.push(c),
            }
        }
        let normalized: PathBuf = components.into_iter().collect();
        if !normalized.starts_with(root) && !normalized.starts_with(canonical_root) {
            return Err(WorkspaceError::HubError(format!(
                "path escapes workspace root: {req_path}"
            )));
        }
        const MAX_SYMLINK_HOPS: usize = 40;
        let mut symlink_hops = 0usize;
        let mut check_path = normalized.clone();
        loop {
            #[allow(clippy::disallowed_methods)]
            match tokio::fs::canonicalize(&check_path).await {
                Ok(canonical) => {
                    let canonical = dunce::simplified(&canonical).to_path_buf();
                    if !canonical.starts_with(canonical_root) {
                        return Err(WorkspaceError::HubError(format!(
                            "path resolves outside workspace root (symlink escape): {req_path}"
                        )));
                    }
                    break;
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        || e.kind() == std::io::ErrorKind::NotADirectory =>
                {
                    if let Ok(md) = tokio::fs::symlink_metadata(&check_path).await
                        && md.file_type().is_symlink()
                    {
                        if symlink_hops >= MAX_SYMLINK_HOPS {
                            return Err(WorkspaceError::HubError(format!(
                                "path resolves outside workspace root (unresolved symlink chain): {req_path}"
                            )));
                        }
                        let Ok(target) = tokio::fs::read_link(&check_path).await else {
                            return Err(WorkspaceError::HubError(format!(
                                "failed to resolve symlink for containment: {req_path}"
                            )));
                        };
                        symlink_hops += 1;
                        check_path = if target.is_absolute() {
                            target
                        } else {
                            check_path
                                .parent()
                                .map(|p| p.join(&target))
                                .unwrap_or(target)
                        };
                        continue;
                    }
                    match check_path.parent() {
                        Some(parent) if parent != check_path => {
                            check_path = parent.to_path_buf();
                        }
                        _ => {
                            tracing::warn!(
                                "symlink containment: parent chain exhausted without canonicalize for {req_path}"
                            );
                            break;
                        }
                    }
                }
                Err(e) => {
                    return Err(WorkspaceError::HubError(format!(
                        "failed to verify path containment: {e}"
                    )));
                }
            }
        }
        Ok(normalized)
    }

    /// Confine `path` to the workspace root (reject `..`, absolute-outside-root, symlink escapes) when confinement is enabled.
    /// Returns the resolved path and an optional walk root: `Some(root)` confines a `list`, `None` leaves it unconfined.
    /// Off by default (see [`WorkspaceConfig::confine_fs_to_workspace_root`](crate::config::WorkspaceConfig::confine_fs_to_workspace_root)).
    pub async fn confine_to_workspace_root(
        &self,
        path: &std::path::Path,
    ) -> WorkspaceResult<(PathBuf, Option<PathBuf>)> {
        if !self.shared.confine_fs_to_workspace_root {
            return Ok((path.to_path_buf(), None));
        }
        let path_str = path.to_str().ok_or_else(|| {
            WorkspaceError::HubError(format!("non-UTF-8 path: {}", path.display()))
        })?;
        let canonical_root = self.canonical_root().await?;
        let confined = self.resolve_service_path(path_str, &canonical_root).await?;
        Ok((confined, Some(canonical_root)))
    }

    /// Like [`Self::confine_to_workspace_root`] but against an alternative trusted root (e.g. a worktree session cwd).
    /// Same gate; unconfined by default.
    pub async fn confine_to_root(
        &self,
        path: &std::path::Path,
        root: &std::path::Path,
    ) -> WorkspaceResult<(PathBuf, Option<PathBuf>)> {
        if !self.shared.confine_fs_to_workspace_root {
            return Ok((path.to_path_buf(), None));
        }
        let path_str = path.to_str().ok_or_else(|| {
            WorkspaceError::HubError(format!("non-UTF-8 path: {}", path.display()))
        })?;
        let canonical_root = Self::canonicalize_root_dir(root).await?;
        let confined = Self::resolve_path_within_root(path_str, root, &canonical_root).await?;
        Ok((confined, Some(canonical_root)))
    }

    /// Open a fuzzy file search index rooted at the workspace cwd.
    pub async fn fuzzy_open(
        &self,
        root: Option<&std::path::Path>,
        request_id: Option<String>,
        hidden: bool,
        session_id: Option<String>,
        target_client_id: crate::file_system::TargetClientId,
    ) -> String {
        let search_root = root.unwrap_or(&self.shared.root_cwd);
        let mut manager = self.shared.fuzzy_searches.lock().await;
        manager.open(
            search_root,
            request_id,
            hidden,
            session_id,
            target_client_id,
        )
    }

    /// Routing info (session id and target client) stored for a search at open time, read by the notification driver to address status updates.
    pub async fn fuzzy_routing(
        &self,
        search_id: &str,
    ) -> (Option<String>, crate::file_system::TargetClientId) {
        let manager = self.shared.fuzzy_searches.lock().await;
        (
            manager.get_session_id(search_id),
            manager.get_target_client_id(search_id),
        )
    }

    /// Run one poll tick for an active fuzzy search.
    /// Returns the next batch of results (paths absolutized against the search root) or a signal to keep polling / stop.
    /// Drives the `x.ai/search/fuzzy/status` notification loop.
    pub async fn fuzzy_poll(
        &self,
        search_id: &str,
        min_generation: usize,
        has_query: bool,
        query_version: usize,
        limit: usize,
    ) -> crate::file_system::FuzzyPollOutcome {
        use crate::file_system::FuzzyPollOutcome;
        let mut manager = self.shared.fuzzy_searches.lock().await;
        if !manager.is_current_query(search_id, query_version) {
            return FuzzyPollOutcome::Stale;
        }
        let root = manager.get_root(search_id);
        match manager.get_results_filtered(search_id, min_generation, has_query) {
            None => {
                if manager.get_results(search_id).is_none() {
                    FuzzyPollOutcome::Closed
                } else {
                    FuzzyPollOutcome::Pending
                }
            }
            Some(mut data) => {
                data.matches.truncate(limit);
                if let Some(root) = &root {
                    for m in &mut data.matches {
                        let path_str = m.path.to_string();
                        if !path_str.starts_with('/') {
                            m.path = root.join(&path_str).to_string_lossy().into_owned().into();
                        }
                    }
                }
                FuzzyPollOutcome::Update(data)
            }
        }
    }

    /// Update the query for an active fuzzy search.
    /// Returns (min_generation, has_query, query_version) if the search exists.
    pub async fn fuzzy_change(
        &self,
        search_id: &str,
        query: &str,
        dirs_only: bool,
    ) -> Option<(usize, bool, usize)> {
        let mut manager = self.shared.fuzzy_searches.lock().await;
        manager.change(search_id, query, dirs_only)
    }

    pub async fn fuzzy_get_results(
        &self,
        search_id: &str,
    ) -> Option<crate::file_system::FuzzySearchData> {
        let mut manager = self.shared.fuzzy_searches.lock().await;
        manager.get_results(search_id)
    }

    pub async fn fuzzy_close(&self, search_id: &str) -> bool {
        let mut manager = self.shared.fuzzy_searches.lock().await;
        manager.close(search_id)
    }

    /// Install the sink used to deliver workspace-originated ext-notifications to the client.
    pub fn set_client_ext_sink(&self, sink: crate::session::ClientExtSink) {
        self.shared.client_ext_sink.store(Arc::new(Some(sink)));
    }

    pub fn has_client_ext_sink(&self) -> bool {
        self.shared.client_ext_sink.load().is_some()
    }

    /// Deliver an ext-notification to the client via the installed sink.
    /// No-op when no sink is set.
    pub fn emit_client_ext(&self, method: String, params: serde_json::Value) {
        if let Some(sink) = self.shared.client_ext_sink.load_full().as_ref() {
            sink(method, params);
        }
    }

    /// Drive the `x.ai/search/fuzzy/status` stream for an active search.
    /// Poll until done / closed / superseded, emitting each new result batch to the client through the ext-notification sink.
    pub async fn run_fuzzy_notifications(
        &self,
        search_id: String,
        min_generation: usize,
        has_query: bool,
        query_version: usize,
        limit: usize,
    ) {
        use crate::file_system::FuzzyPollOutcome;
        use std::time::Duration;
        use tokio::time::interval;
        let (session_id, target_client_id) = self.fuzzy_routing(&search_id).await;
        let context_id = session_id.unwrap_or_else(|| "agent".to_string());
        let mut poll_interval = interval(Duration::from_millis(25));
        let mut last_generation: Option<usize> = None;
        let max_polls = 400;
        poll_interval.tick().await;
        for _ in 0..max_polls {
            poll_interval.tick().await;
            let data = match self
                .fuzzy_poll(&search_id, min_generation, has_query, query_version, limit)
                .await
            {
                FuzzyPollOutcome::Stale | FuzzyPollOutcome::Closed => break,
                FuzzyPollOutcome::Pending => continue,
                FuzzyPollOutcome::Update(data) => data,
            };
            if last_generation == Some(data.generation) {
                if data.done {
                    break;
                }
                continue;
            }
            last_generation = Some(data.generation);
            let mut params = serde_json::json!({
                "sessionId": context_id.as_str(),
                "searchId": search_id.as_str(),
                "matches": serde_json::to_value(&data.matches).unwrap_or_default(),
                "total": data.total,
                "done": data.done,
                "generation": data.generation,
            });
            if !target_client_id.is_none()
                && let Some(obj) = params.as_object_mut()
            {
                obj.insert(
                    "_meta".to_owned(),
                    serde_json::json!({
                        "targetClientId": serde_json::to_value(&target_client_id).unwrap_or_default(),
                    }),
                );
            }
            self.emit_client_ext("x.ai/search/fuzzy/status".to_string(), params);
            if data.done {
                break;
            }
        }
    }

    /// Run a streaming content (ripgrep) search rooted at `cwd`, emitting each batch as `x.ai/search/content/status` via the client sink.
    /// Returns the final result.
    pub async fn run_content_search(
        &self,
        cwd: std::path::PathBuf,
        context_id: String,
        params: crate::file_system::ContentSearchParams,
    ) -> crate::error::WorkspaceResult<crate::file_system::ContentSearchData> {
        let handle = self.clone();
        crate::file_system::content_search_streaming(&cwd, &params, move |batch| {
            let params = serde_json::json!({
                "sessionId": context_id.as_str(),
                "files": serde_json::to_value(&batch.files).unwrap_or_default(),
                "totalMatches": batch.total_matches,
                "totalFiles": batch.total_files,
                "done": batch.done,
                "truncated": batch.truncated,
            });
            handle.emit_client_ext("x.ai/search/content/status".to_string(), params);
        })
        .await
        .map_err(|e| WorkspaceError::HubError(e.to_string()))
    }

    pub fn session(&self, session_id: &str) -> Option<Arc<WorkspaceSession>> {
        self.shared.sessions.read().get(session_id).cloned()
    }

    /// IDs of all sessions currently bound to this workspace.
    pub fn session_ids(&self) -> Vec<String> {
        self.shared.sessions.read().keys().cloned().collect()
    }

    pub fn session_count(&self) -> usize {
        self.shared.sessions.read().len()
    }

    /// Fork a new subagent session. Clones (not references) the parent's tool config and env.
    pub async fn fork_session(
        &self,
        config: AgentSessionConfig,
    ) -> WorkspaceResult<Arc<WorkspaceSession>> {
        if config.agent_id.is_empty() {
            return Err(WorkspaceError::EmptyAgentId);
        }
        let parent_id = config.parent_session_id.clone().ok_or_else(|| {
            WorkspaceError::ParentSessionNotFound(
                "fork_session requires an explicit parent_session_id".into(),
            )
        })?;
        let parent = self
            .shared
            .sessions
            .read()
            .get(&parent_id)
            .cloned()
            .ok_or_else(|| WorkspaceError::ParentSessionNotFound(parent_id.clone()))?;
        if !config.capability_mode.is_subset_of(parent.capability_mode) {
            return Err(WorkspaceError::CapabilityWidening {
                parent: parent.capability_mode,
                child: config.capability_mode,
            });
        }
        if parent.fork_budget == 0 {
            return Err(WorkspaceError::MaxDepthExceeded { parent: parent_id });
        }
        let new_depth = parent.depth.saturating_add(1);
        let new_fork_budget = parent.fork_budget.saturating_sub(1).min(config.max_depth);
        let mut baseline = config
            .tool_config
            .clone()
            .unwrap_or_else(|| (*parent.effective_tool_config()).clone());
        let active_agent_message_id = xai_grok_tools::registry::types::ToolConfig::for_tool::<
            xai_grok_tools::implementations::grok_build::SendSubagentMessageTool,
        >()
        .id;
        baseline.tools.retain(|tool| {
            tool.kind != Some(xai_grok_tools::types::tool::ToolKind::ActiveAgentMessage)
                && tool.id != active_agent_message_id
        });
        let cwd = config
            .cwd_override
            .clone()
            .unwrap_or_else(|| parent.cwd().to_path_buf());
        let mut env: std::collections::HashMap<String, String> = (**parent.session_env()).clone();
        env.extend(config.extra_env.clone());
        let session_env = Arc::new(env);
        let inherited_viewer_ctx = parent.viewer_ctx().cloned();
        let (effective, toolset, terminal_backend) = resolve_session_toolset(
            baseline,
            config.capability_mode,
            &[],
            &[],
            cwd.clone(),
            session_env.clone(),
            &config.agent_id,
            self.shared.session_factory.as_ref(),
            self.shared.lsp.clone(),
            inherited_viewer_ctx.clone(),
            None,
        )?;
        let (hunk_event_tx, _hunk_event_rx) = tokio::sync::mpsc::unbounded_channel();
        let hunk_cancel = tokio_util::sync::CancellationToken::new();
        let hunk_tracker = HunkTrackerActor::spawn(
            config.agent_id.clone(),
            cwd.clone(),
            hunk_event_tx,
            TrackingMode::AllDirty,
            hunk_cancel.clone(),
        );
        let session = Arc::new(WorkspaceSession::new(
            config.agent_id.clone(),
            cwd,
            session_env,
            config.capability_mode,
            new_depth,
            new_fork_budget,
            Arc::new(effective),
            toolset,
            terminal_backend,
            hunk_tracker,
            Some(hunk_cancel),
            inherited_viewer_ctx,
        ));
        self.insert_session_guarded(&session)?;
        record_toolset_swap(&self.shared.activity_tracker, "fork", session.session_id());
        Ok(session)
    }

    pub fn drop_session(&self, caller_session_id: &str, session_id: &str) -> WorkspaceResult<()> {
        let session = self.unmap_session(caller_session_id, session_id)?;
        self.finalize_dropped_session(&session);
        Ok(())
    }

    /// [`Self::drop_session`] only while `bound`, the caller's earlier capture, is still the session's
    /// toolset. Compare and unmap share the map's write lock, so a swap cannot land between them.
    /// The teardown hooks run after the guard drops; a successor that creates the id in that gap
    /// keeps its binding and only loses lazily re-created side entries.
    pub(crate) fn drop_session_if_bound(
        &self,
        session_id: &str,
        bound: &Arc<xai_grok_tools::registry::types::FinalizedToolset>,
    ) -> bool {
        let session = {
            let mut sessions = self.shared.sessions.write();
            if !sessions
                .get(session_id)
                .is_some_and(|session| Arc::ptr_eq(&session.toolset(), bound))
            {
                return false;
            }
            sessions.remove(session_id)
        };
        let Some(session) = session else {
            return false;
        };
        self.on_session_ended(session_id);
        self.finalize_dropped_session(&session);
        true
    }

    /// Swap a mapped session's toolset under the map's read lock; `false` when the id is not mapped.
    /// Holding the lock keeps the swap out of [`Self::drop_session_if_bound`]'s compare-and-remove.
    pub(crate) fn replace_session_toolset_if_mapped(
        &self,
        session_id: &str,
        toolset: Arc<xai_grok_tools::registry::types::FinalizedToolset>,
    ) -> bool {
        let sessions = self.shared.sessions.read();
        let Some(session) = sessions.get(session_id) else {
            return false;
        };
        session.replace(session.effective_tool_config(), toolset);
        true
    }

    /// Authorize and remove the session from the map, returning the Arc so the caller can finish teardown on it.
    fn unmap_session(
        &self,
        caller_session_id: &str,
        session_id: &str,
    ) -> WorkspaceResult<Arc<WorkspaceSession>> {
        if caller_session_id != session_id {
            return Err(WorkspaceError::Unauthorized {
                caller: caller_session_id.to_owned(),
                target: session_id.to_owned(),
            });
        }
        let mut sessions = self.shared.sessions.write();
        let Some(session) = sessions.remove(session_id) else {
            return Err(WorkspaceError::SessionNotFound(session_id.to_owned()));
        };
        Ok(session)
    }

    fn finalize_dropped_session(&self, session: &Arc<WorkspaceSession>) {
        session.shutdown_terminal_backend();
        session.shutdown_browser_service();
        session.cancel_hunk_tracker();
    }

    /// Minimal handle for local mode. Requires Tokio runtime.
    pub fn new_minimal(
        cwd: std::path::PathBuf,
        identity: WorkspaceIdentity,
        project_lsp_trusted: bool,
    ) -> WorkspaceResult<Self> {
        use crate::session::tool_config::WorkspaceSessionContextFactory;
        let config = WorkspaceConfig {
            root_cwd: cwd,
            default_tool_config: xai_grok_tools::registry::types::ToolServerConfig {
                tools: vec![],
                behavior_preset: None,
            },
            respect_gitignore: false,
            memory_config: None,
            event_buffer_capacity: DEFAULT_EVENT_BUFFER_CAPACITY,
            session_factory: Arc::new(WorkspaceSessionContextFactory::new()),
            hook_global_sources: vec![],
            hook_project_sources: vec![],
            skills_config: Default::default(),
            plugin_discovery_config: Default::default(),
            project_lsp_trusted,
            confine_fs_to_workspace_root: false,
        };
        Self::build(
            config,
            ephemeral_workspace_home(),
            events_enabled(),
            rewind_all_outcomes_from_env(),
            identity,
        )
    }
}

/// Compute SHA-256 hex digest.
pub(crate) fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(data))
}

/// Resolve `$GROK_WORKSPACE_HOME`, the workspace-owned on-disk state root. `<grok_home>/workspace`, where `<grok_home>` honours `$GROK_HOME` and otherwise falls back to `~/.grok` (see [`xai_grok_config::grok_home`]).
pub fn resolve_workspace_home() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("GROK_WORKSPACE_HOME")
        && !p.trim().is_empty()
    {
        return std::path::PathBuf::from(p);
    }
    xai_grok_config::grok_home().join("workspace")
}

/// Whether per-session `events.jsonl` recording is enabled (`GROK_WORKSPACE_EVENTS_ENABLED=true`). Any other value (including unset) keeps the legacy behaviour.
/// [`WorkspaceShared::session_event_writer`] hands back [`EventWriter::noop()`](xai_grok_session_events::EventWriter::noop).
fn events_enabled() -> bool {
    std::env::var("GROK_WORKSPACE_EVENTS_ENABLED").as_deref() == Ok("true")
}

/// Single source of truth for mapping a turn-hook outcome to the `events.jsonl` [`TurnOutcomeLabel`].
/// Kept as one `match` so the two enums cannot drift and the mapping is never duplicated across call sites.
fn turn_outcome_label(outcome: xai_tool_protocol::turn_hook::TurnHookOutcome) -> TurnOutcomeLabel {
    use xai_tool_protocol::turn_hook::TurnHookOutcome;
    match outcome {
        TurnHookOutcome::Completed => TurnOutcomeLabel::Completed,
        TurnHookOutcome::Cancelled => TurnOutcomeLabel::Cancelled,
        TurnHookOutcome::Error => TurnOutcomeLabel::Error,
        _ => TurnOutcomeLabel::Error,
    }
}

/// Decode the wire `session_relationship` string into the `events.jsonl` enum.
/// Unknown values map to the safe default `Primary`; the snake_case forms are pinned by `session_relationship_wire_forms_round_trip`.
fn decode_session_relationship(s: &str) -> SessionRelationship {
    match s {
        "subagent" => SessionRelationship::Subagent,
        _ => SessionRelationship::Primary,
    }
}

/// Decode the bare snake_case `cancellation_category` string into the `events.jsonl` enum.
/// Unrecognised values decode to `None` rather than failing the whole `TurnEnded` emission.
fn decode_cancellation_category(s: Option<&str>) -> Option<CancellationCategory> {
    s.and_then(|s| {
        serde_json::from_value::<CancellationCategory>(serde_json::Value::String(s.to_owned())).ok()
    })
}

/// Per-process ephemeral workspace home for handles constructed without a real workspace home (tests, local mode).
fn ephemeral_workspace_home() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("grok-workspace-ephemeral-{}", std::process::id()))
}

/// Resolve `workspace_rewind_all_outcomes` from `GROK_WORKSPACE_REWIND_ALL_OUTCOMES` (default off).
fn rewind_all_outcomes_from_env() -> bool {
    xai_grok_config::env_bool("GROK_WORKSPACE_REWIND_ALL_OUTCOMES").unwrap_or(false)
}

#[cfg(any(test, feature = "test-support"))]
impl WorkspaceHandle {
    fn test_config(
        root_cwd: std::path::PathBuf,
        factory: std::sync::Arc<
            crate::session::tool_config::test_support::TestSessionContextFactory,
        >,
    ) -> crate::config::WorkspaceConfig {
        use crate::config::{DEFAULT_EVENT_BUFFER_CAPACITY, WorkspaceConfig};
        use crate::session::tool_config::test_support::baseline_config;
        WorkspaceConfig {
            root_cwd,
            default_tool_config: baseline_config(),
            respect_gitignore: false,
            memory_config: None,
            event_buffer_capacity: DEFAULT_EVENT_BUFFER_CAPACITY,
            session_factory: factory,
            hook_global_sources: vec![],
            hook_project_sources: vec![],
            skills_config: Default::default(),
            plugin_discovery_config: Default::default(),
            project_lsp_trusted: true,
            confine_fs_to_workspace_root: false,
        }
    }

    /// Test handle backed by a temp dir. Zero sessions; `TempDir` kept alive via `Arc`.
    pub fn for_test() -> Self {
        use crate::session::tool_config::test_support::TestSessionContextFactory;
        let factory = std::sync::Arc::new(TestSessionContextFactory::new());
        let root_cwd = factory.temp.path().to_path_buf();
        Self::new(Self::test_config(root_cwd, factory))
            .expect("test workspace handle construction must succeed")
    }

    /// Like [`Self::for_test`] but rooted at `root` (must exist on disk).
    pub fn for_test_in(root: &std::path::Path) -> Self {
        use crate::session::tool_config::test_support::TestSessionContextFactory;
        let factory = std::sync::Arc::new(TestSessionContextFactory::new());
        Self::new(Self::test_config(root.to_path_buf(), factory))
            .expect("test workspace handle construction must succeed")
    }
}

#[cfg(test)]
#[path = "handle_tests.rs"]
pub(crate) mod tests;
