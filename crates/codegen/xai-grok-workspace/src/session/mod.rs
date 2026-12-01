pub(crate) mod checkpoint;
pub(crate) mod checkpoint_store;
pub mod file_state;
pub mod git;
pub(crate) mod git_gate;
pub mod jj;
pub(crate) mod swap_policy;
pub mod tool_config;

use crate::capability::CapabilityMode;
use crate::config::{MemoryConfig, SessionContextFactory};
use crate::file_system::{AsyncFsWrapper, LocalFs};
use crate::identity::WorkspaceIdentity;
use crate::session::file_state::FileStateTracker;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use xai_grok_tools::registry::types::{FinalizedToolset, ToolServerConfig};
use xai_hunk_tracker::HunkTrackerHandle;
use xai_tool_runtime::WorkspaceViewerContext;

/// Minimal result types for git error reporting (duplicated from shell session/result).
pub mod result {
    use serde::Serialize;

    #[derive(Debug, Serialize)]
    pub struct ExtMethodError {
        pub code: i32,
        pub message: String,
        pub data: Option<serde_json::Value>,
    }

    impl ExtMethodError {
        pub fn with_data(code: i32, msg: String, data: impl Serialize) -> Self {
            Self {
                code,
                message: msg,
                data: serde_json::to_value(data).ok(),
            }
        }
    }

    #[derive(Debug)]
    pub struct ExtMethodResult<T> {
        pub result: Option<T>,
        pub error: Option<serde_json::Value>,
    }
}

/// Per-session state held in [`WorkspaceShared::sessions`].
///
/// The `effective_tool_config` baseline and the resolved `toolset` are kept under a single `RwLock` so a hot reload swaps both atomically.
pub struct WorkspaceSession {
    pub(crate) session_id: String,
    pub(crate) cwd: PathBuf,
    pub(crate) session_env: Arc<HashMap<String, String>>,
    pub(crate) capability_mode: CapabilityMode,
    pub(crate) depth: u32,
    pub(crate) fork_budget: u32,
    pub(crate) hunk_tracker: HunkTrackerHandle,
    /// Cancel token for the workspace-spawned hunk tracker. [`Self::cancel_hunk_tracker`] fires it on session teardown.
    /// `None` when the tracker is externally owned, so teardown must not cancel a tracker the caller still holds.
    pub(crate) hunk_tracker_cancel: Option<tokio_util::sync::CancellationToken>,
    pub(crate) file_state_tracker: Arc<FileStateTracker>,
    /// Per-turn hunk deltas keyed by `prompt_index`, captured at finalize and replayed on rewind (only when `workspace_rewind_hunks` is on).
    pub(crate) hunk_checkpoints:
        Arc<tokio::sync::Mutex<HashMap<usize, xai_hunk_tracker::HunkTurnDelta>>>,
    /// Git domain of the per-prompt rewind checkpoints (HEAD and the staged set).
    pub(crate) git_checkpoints: crate::session::git::GitCheckpointStore,
    /// Disk-backed durability mirror for finalized checkpoints, fronted by an in-memory cache. Only a mirror: restore stays in-process.
    pub(crate) checkpoint_store: crate::session::checkpoint_store::CheckpointStore,
    pub(crate) async_fs: AsyncFsWrapper,
    inner: RwLock<WorkspaceSessionInner>,
    /// Per-session lock that serialises toolset updates.
    pub(crate) update_lock: tokio::sync::Mutex<()>,
    /// Per-user feature-flag bag resolved at session-bind time, frozen for the session lifetime.
    pub(crate) viewer_ctx: Option<WorkspaceViewerContext>,
    /// Auto-approve (YOLO) state, refreshed by each before-turn hook.
    pub(crate) yolo_mode: std::sync::atomic::AtomicBool,
    /// Session-lifetime terminal backend (background-task registry and persistent shell).
    terminal_backend: crate::config::SessionTerminalBackend,
    /// Canonical JSON of the explicit toolset this session was created with.
    pub(crate) bind_tool_config_fingerprint: std::sync::Mutex<Option<serde_json::Value>>,
    /// The last rebuild failed and kept a stale toolset; cleared by any successful install.
    stale_resolve: std::sync::atomic::AtomicBool,
}

struct WorkspaceSessionInner {
    effective_tool_config: Arc<ToolServerConfig>,
    toolset: Arc<FinalizedToolset>,
}

impl std::fmt::Debug for WorkspaceSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceSession")
            .field("session_id", &self.session_id)
            .field("cwd", &self.cwd())
            .field("capability_mode", &self.capability_mode)
            .field("depth", &self.depth)
            .field("fork_budget", &self.fork_budget)
            .finish_non_exhaustive()
    }
}

impl WorkspaceSession {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        session_id: String,
        cwd: PathBuf,
        session_env: Arc<HashMap<String, String>>,
        capability_mode: CapabilityMode,
        depth: u32,
        fork_budget: u32,
        effective_tool_config: Arc<ToolServerConfig>,
        toolset: Arc<FinalizedToolset>,
        terminal_backend: crate::config::SessionTerminalBackend,
        hunk_tracker: HunkTrackerHandle,
        hunk_tracker_cancel: Option<tokio_util::sync::CancellationToken>,
        viewer_ctx: Option<WorkspaceViewerContext>,
    ) -> Self {
        let async_fs = AsyncFsWrapper::new(Arc::new(LocalFs::new(cwd.clone())));
        let file_state_tracker = Arc::new(FileStateTracker::new());
        let checkpoint_store =
            crate::session::checkpoint_store::CheckpointStore::new(&cwd, &session_id);
        Self {
            session_id,
            cwd,
            session_env,
            capability_mode,
            depth,
            fork_budget,
            hunk_tracker,
            hunk_tracker_cancel,
            file_state_tracker,
            hunk_checkpoints: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            git_checkpoints: crate::session::git::GitCheckpointStore::new(),
            checkpoint_store,
            async_fs,
            inner: RwLock::new(WorkspaceSessionInner {
                effective_tool_config,
                toolset,
            }),
            terminal_backend,
            update_lock: tokio::sync::Mutex::new(()),
            bind_tool_config_fingerprint: std::sync::Mutex::new(None),
            stale_resolve: std::sync::atomic::AtomicBool::new(false),
            viewer_ctx,
            yolo_mode: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn session_env(&self) -> &Arc<HashMap<String, String>> {
        &self.session_env
    }

    pub fn capability_mode(&self) -> CapabilityMode {
        self.capability_mode
    }

    pub fn depth(&self) -> u32 {
        self.depth
    }

    pub fn fork_budget(&self) -> u32 {
        self.fork_budget
    }

    pub fn hunk_tracker(&self) -> &HunkTrackerHandle {
        &self.hunk_tracker
    }

    /// Per-user feature-flag bag resolved at session-bind time.
    pub fn viewer_ctx(&self) -> Option<&WorkspaceViewerContext> {
        self.viewer_ctx.as_ref()
    }

    pub fn yolo_mode(&self) -> bool {
        self.yolo_mode.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_yolo_mode(&self, enabled: bool) {
        self.yolo_mode
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn file_state_tracker(&self) -> &Arc<FileStateTracker> {
        &self.file_state_tracker
    }

    /// Git domain of the per-prompt rewind checkpoints.
    pub fn git_checkpoints(&self) -> &crate::session::git::GitCheckpointStore {
        &self.git_checkpoints
    }

    pub fn async_fs(&self) -> &AsyncFsWrapper {
        &self.async_fs
    }

    /// The session-lifetime terminal backend, injected into every toolset re-resolve so background tasks and shell state survive swaps.
    pub(crate) fn terminal_backend(
        &self,
    ) -> &Arc<dyn xai_grok_tools::computer::types::TerminalBackend> {
        self.terminal_backend.backend()
    }

    /// Explicitly shut the session's terminal backend down (kills all of its child process groups and stops its actor).
    pub(crate) fn shutdown_terminal_backend(&self) {
        self.terminal_backend.shutdown();
    }

    /// No-op when the browser tools are compiled out.
    pub(crate) fn shutdown_browser_service(&self) {}

    /// Cancel the workspace-spawned hunk-tracker actor, if this session owns one.
    pub(crate) fn cancel_hunk_tracker(&self) {
        if let Some(token) = &self.hunk_tracker_cancel {
            token.cancel();
        }
    }

    /// Return the current resolved toolset (snapshot).
    pub fn toolset(&self) -> Arc<FinalizedToolset> {
        self.inner.read().toolset.clone()
    }

    /// Whether the current toolset's `Terminal` resource is the session-owned backend.
    pub(crate) async fn toolset_terminal_is_session_owned(&self) -> bool {
        let toolset = self.toolset();
        let res = toolset.resources.lock().await;
        match res.get::<xai_grok_tools::types::resources::Terminal>() {
            Some(t) => Arc::ptr_eq(&t.0, self.terminal_backend()),
            None => true,
        }
    }

    /// Return the current effective tool config baseline.
    pub fn effective_tool_config(&self) -> Arc<ToolServerConfig> {
        self.inner.read().effective_tool_config.clone()
    }

    /// Whether the last rebuild failed and left the live toolset stale.
    pub(crate) fn stale_resolve(&self) -> bool {
        self.stale_resolve
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Mark the live toolset stale.
    pub(crate) fn mark_stale_resolve(&self) {
        self.stale_resolve
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Clear the stale marker: a freshly resolved toolset was installed.
    pub(crate) fn clear_stale_resolve(&self) {
        self.stale_resolve
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// Record the explicit bind toolset (or `None` for a default resolution) this session's toolset was resolved from.
    pub(crate) fn set_bind_tool_config_fingerprint(&self, fingerprint: Option<serde_json::Value>) {
        *self
            .bind_tool_config_fingerprint
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = fingerprint;
    }

    /// Replace both the baseline config and the resolved toolset atomically.
    pub(crate) fn replace(
        &self,
        new_effective_tool_config: Arc<ToolServerConfig>,
        new_toolset: Arc<FinalizedToolset>,
    ) {
        let mut w = self.inner.write();
        w.effective_tool_config = new_effective_tool_config;
        w.toolset = new_toolset;
    }
}

/// Sink for delivering a workspace-originated ext-notification (method and params JSON) to the client.
pub type ClientExtSink = std::sync::Arc<dyn Fn(String, serde_json::Value) + Send + Sync>;

/// Workspace-wide shared state.
pub struct WorkspaceShared {
    pub(crate) default_tool_config: ToolServerConfig,
    /// See [`crate::config::WorkspaceConfig::confine_fs_to_workspace_root`].
    pub(crate) confine_fs_to_workspace_root: bool,
    /// Workspace root directory. Independent of any session; stored here so it survives session creation/deletion.
    pub(crate) root_cwd: std::path::PathBuf,
    pub(crate) sessions: RwLock<HashMap<String, Arc<WorkspaceSession>>>,
    pub(crate) session_factory: Arc<dyn SessionContextFactory>,
    pub(crate) events: tokio::sync::broadcast::Sender<xai_grok_workspace_types::WorkspaceEvent>,
    pub(crate) respect_gitignore: bool,
    pub(crate) memory_config: Option<MemoryConfig>,
    pub(crate) hook_registry: Arc<parking_lot::RwLock<xai_grok_hooks::discovery::HookRegistry>>,
    pub(crate) hook_load_errors: Vec<xai_grok_hooks::error::HookError>,
    /// Skill discovery configuration (extra paths, ignore prefixes).
    pub(crate) skills_config: crate::discovery::SkillsConfig,
    /// Plugin discovery configuration (CLI dirs, config paths, disabled/enabled lists).
    pub(crate) plugin_discovery_config: crate::discovery::PluginDiscoveryConfig,
    /// Sink for workspace-originated ext-notifications to the client (e.g. `x.ai/search/fuzzy/status`).
    pub(crate) client_ext_sink: arc_swap::ArcSwap<Option<ClientExtSink>>,
    pub(crate) activity_tracker: std::sync::Arc<crate::activity::ActivityTracker>,
    /// Owner identity, captured at construction.
    pub(crate) identity: WorkspaceIdentity,
    /// Workspace-level fuzzy search manager.
    pub(crate) fuzzy_searches:
        std::sync::Arc<tokio::sync::Mutex<crate::file_system::FuzzySearchManager>>,
    pub(crate) lsp: Option<std::sync::Arc<dyn xai_grok_tools::implementations::lsp::LspBackend>>,
    /// Finalize the FS rewind checkpoint on non-`Completed` turn-end outcomes (from `GROK_WORKSPACE_REWIND_ALL_OUTCOMES`, default off).
    pub(crate) workspace_rewind_all_outcomes: bool,
    /// Resolved `$GROK_WORKSPACE_HOME`, the workspace-owned on-disk state root (`<grok_home>/workspace` by default).
    pub(crate) workspace_home: std::path::PathBuf,
    /// Whether per-session `events.jsonl` recording is enabled (`GROK_WORKSPACE_EVENTS_ENABLED=true`).
    pub(crate) events_enabled: bool,
    /// Per-session `events.jsonl` writers, keyed by `session_id`, lazily opened on first use under `workspace_home/sessions/{session_id}/`.
    pub(crate) session_event_writers:
        Arc<dashmap::DashMap<String, xai_grok_session_events::EventWriter>>,
}

impl WorkspaceShared {
    /// Workspace root directory.
    pub fn root_cwd(&self) -> &std::path::Path {
        &self.root_cwd
    }

    /// Resolved `$GROK_WORKSPACE_HOME`, the workspace-owned on-disk state root.
    pub fn workspace_home(&self) -> &std::path::Path {
        &self.workspace_home
    }

    /// Return the per-session `events.jsonl` writer for `session_id`, opened and cached on first use under `workspace_home/sessions/{session_id}/`.
    pub(crate) fn session_event_writer(
        &self,
        session_id: &str,
    ) -> xai_grok_session_events::EventWriter {
        get_or_open_session_writer(
            self.events_enabled,
            &self.session_event_writers,
            &self.workspace_home,
            session_id,
        )
    }

    /// Like `session_event_writer` but never opens a new writer.
    #[allow(dead_code)]
    pub(crate) fn session_event_writer_cached(
        &self,
        session_id: &str,
    ) -> Option<xai_grok_session_events::EventWriter> {
        if !self.events_enabled {
            return None;
        }
        self.session_event_writers
            .get(session_id)
            .map(|w| w.value().clone())
    }

    /// Resolved owner identity of this workspace.
    pub(crate) fn identity(&self) -> &WorkspaceIdentity {
        &self.identity
    }

    pub fn default_tool_config(&self) -> &ToolServerConfig {
        &self.default_tool_config
    }

    pub fn respect_gitignore(&self) -> bool {
        self.respect_gitignore
    }

    pub fn memory_config(&self) -> Option<&MemoryConfig> {
        self.memory_config.as_ref()
    }

    pub fn activity_tracker(&self) -> &std::sync::Arc<crate::activity::ActivityTracker> {
        &self.activity_tracker
    }

    pub fn fuzzy_searches(
        &self,
    ) -> &std::sync::Arc<tokio::sync::Mutex<crate::file_system::FuzzySearchManager>> {
        &self.fuzzy_searches
    }

    pub fn subscribe_events(
        &self,
    ) -> tokio::sync::broadcast::Receiver<xai_grok_workspace_types::WorkspaceEvent> {
        self.events.subscribe()
    }

    /// Skill discovery configuration (extra paths and ignore prefixes).
    pub fn skills_config(&self) -> &crate::discovery::SkillsConfig {
        &self.skills_config
    }

    /// Plugin discovery configuration (CLI dirs, config paths, disabled/enabled lists).
    pub fn plugin_discovery_config(&self) -> &crate::discovery::PluginDiscoveryConfig {
        &self.plugin_discovery_config
    }
}

/// Core get-or-open logic for a session's `events.jsonl` writer, factored out of [`WorkspaceShared::session_event_writer`].
pub(crate) fn get_or_open_session_writer(
    enabled: bool,
    writers: &dashmap::DashMap<String, xai_grok_session_events::EventWriter>,
    workspace_home: &Path,
    session_id: &str,
) -> xai_grok_session_events::EventWriter {
    use xai_grok_session_events::EventWriter;
    if !enabled {
        return EventWriter::noop();
    }
    if let Some(existing) = writers.get(session_id) {
        return existing.value().clone();
    }
    let sessions_root = workspace_home.join("sessions");
    let dir = sessions_root.join(session_id);
    let create = xai_grok_config::create_dir_all_owner_only(&dir);
    xai_grok_config::set_dir_owner_only(&sessions_root);
    if let Err(e) = create {
        tracing::warn!(
            session_id = %session_id,
            dir = %dir.display(),
            error = %e,
            "failed to create session event dir; events.jsonl disabled for this session (will retry on next use)"
        );
        return EventWriter::noop();
    }
    let writer = EventWriter::open(&dir);
    writers
        .entry(session_id.to_owned())
        .or_insert(writer)
        .clone()
}

#[cfg(test)]
mod tests {
    use super::get_or_open_session_writer;
    use dashmap::DashMap;
    use xai_grok_session_events::{Event, EventWriter};

    fn count_lines(path: &std::path::Path) -> usize {
        std::fs::read_to_string(path)
            .unwrap()
            .trim()
            .lines()
            .count()
    }

    #[test]
    fn flag_off_returns_noop_and_creates_nothing() {
        let home = tempfile::tempdir().unwrap();
        let writers: DashMap<String, EventWriter> = DashMap::new();
        let w = get_or_open_session_writer(false, &writers, home.path(), "sess-a");
        w.emit(Event::ToolStarted {
            tool_name: "read_file".into(),
        });
        assert!(writers.is_empty(), "flag-off must not cache a writer");
        let sess_dir = home.path().join("sessions").join("sess-a");
        assert!(
            !sess_dir.exists(),
            "flag-off must not create the session dir or events.jsonl"
        );
    }

    #[cfg(unix)]
    #[test]
    fn flag_on_creates_owner_only_session_event_dir() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let writers: DashMap<String, EventWriter> = DashMap::new();
        let root = home.path().join("sessions");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = get_or_open_session_writer(true, &writers, home.path(), "sess-perm");
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode(&root.join("sess-perm")),
            0o700,
            "session event dir must be 0700"
        );
        assert_eq!(mode(&root), 0o700, "loose sessions root must heal to 0700");
    }

    #[test]
    fn flag_on_opens_and_writes_real_content() {
        let home = tempfile::tempdir().unwrap();
        let writers: DashMap<String, EventWriter> = DashMap::new();
        let w = get_or_open_session_writer(true, &writers, home.path(), "sess-b");
        w.emit(Event::YoloToggled { enabled: true });
        assert_eq!(writers.len(), 1, "flag-on must cache the opened writer");
        let path = home
            .path()
            .join("sessions")
            .join("sess-b")
            .join("events.jsonl");
        let text = std::fs::read_to_string(&path).unwrap();
        let v: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(v.get("type").and_then(|v| v.as_str()), Some("yolo_toggled"));
        assert_eq!(v.get("enabled"), Some(&serde_json::json!(true)));
        assert!(v.get("ts").and_then(|v| v.as_str()).is_some());
    }

    #[test]
    fn second_call_reuses_one_cache_entry() {
        let home = tempfile::tempdir().unwrap();
        let writers: DashMap<String, EventWriter> = DashMap::new();
        get_or_open_session_writer(true, &writers, home.path(), "sess-c").emit(
            Event::ToolStarted {
                tool_name: "a".into(),
            },
        );
        get_or_open_session_writer(true, &writers, home.path(), "sess-c").emit(
            Event::ToolStarted {
                tool_name: "b".into(),
            },
        );
        assert_eq!(writers.len(), 1, "same session must reuse one cache entry");
        let path = home
            .path()
            .join("sessions")
            .join("sess-c")
            .join("events.jsonl");
        assert_eq!(count_lines(&path), 2);
    }

    #[test]
    fn reopen_after_restart_appends() {
        let home = tempfile::tempdir().unwrap();
        {
            let writers: DashMap<String, EventWriter> = DashMap::new();
            get_or_open_session_writer(true, &writers, home.path(), "sess-d").emit(
                Event::ToolStarted {
                    tool_name: "before-restart".into(),
                },
            );
        }
        {
            let writers: DashMap<String, EventWriter> = DashMap::new();
            get_or_open_session_writer(true, &writers, home.path(), "sess-d").emit(
                Event::ToolStarted {
                    tool_name: "after-restart".into(),
                },
            );
        }
        let path = home
            .path()
            .join("sessions")
            .join("sess-d")
            .join("events.jsonl");
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.trim().lines().collect();
        assert_eq!(
            lines.len(),
            2,
            "re-open after restart must append, preserving the earlier line"
        );
        let [first_line, second_line] = lines.as_slice() else {
            panic!("expected two event lines: {lines:?}");
        };
        let first: serde_json::Value = serde_json::from_str(first_line).unwrap();
        assert_eq!(
            first.get("tool_name").and_then(|v| v.as_str()),
            Some("before-restart")
        );
        let second: serde_json::Value = serde_json::from_str(second_line).unwrap();
        assert_eq!(
            second.get("tool_name").and_then(|v| v.as_str()),
            Some("after-restart")
        );
    }
}
