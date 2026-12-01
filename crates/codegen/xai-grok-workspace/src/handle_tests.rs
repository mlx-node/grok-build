use super::*;
use crate::capability::CapabilityMode;
use crate::config::{AgentSessionConfig, DEFAULT_EVENT_BUFFER_CAPACITY, WorkspaceConfig};
use crate::error::WorkspaceError;
use crate::identity::WorkspaceIdentity;
use crate::session::tool_config::resolve_session_toolset;
use crate::session::tool_config::test_support::{TestSessionContextFactory, baseline_config, tc};
use std::sync::Arc;
use xai_grok_tools::registry::types::ToolServerConfig;
use xai_grok_tools::types::tool::ToolKind;

/// Create a test workspace handle with a "main" session pre-created.
pub(crate) fn make_handle() -> WorkspaceHandle {
    make_handle_with_rewind_all_outcomes(false)
}

/// [`make_handle`] with fs confinement on.
pub(crate) fn make_confining_handle() -> WorkspaceHandle {
    make_handle_inner(false, true)
}

/// [`make_handle`] with an explicit `workspace_rewind_all_outcomes` value.
pub(crate) fn make_handle_with_rewind_all_outcomes(enabled: bool) -> WorkspaceHandle {
    make_handle_inner(enabled, false)
}

fn make_handle_inner(
    rewind_all_outcomes: bool,
    confine_fs_to_workspace_root: bool,
) -> WorkspaceHandle {
    make_handle_with_factory(
        Arc::new(TestSessionContextFactory::new()),
        rewind_all_outcomes,
        confine_fs_to_workspace_root,
    )
}

fn make_handle_with_factory(
    factory: Arc<TestSessionContextFactory>,
    rewind_all_outcomes: bool,
    confine_fs_to_workspace_root: bool,
) -> WorkspaceHandle {
    let cwd = factory.temp.path().to_path_buf();
    let config = WorkspaceConfig {
        root_cwd: cwd,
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
        confine_fs_to_workspace_root,
    };
    let handle = WorkspaceHandle::build(
        config,
        ephemeral_workspace_home(),
        false,
        rewind_all_outcomes,
        WorkspaceIdentity::default(),
    )
    .expect("handle construction should succeed");
    handle
        .create_session("main")
        .expect("create main session should succeed");
    handle
}

#[test]
fn rewind_outcome_label_maps_each_variant() {
    assert_eq!(
        rewind_outcome_label(TurnHookOutcome::Completed),
        "completed"
    );
    assert_eq!(
        rewind_outcome_label(TurnHookOutcome::Cancelled),
        "cancelled"
    );
    assert_eq!(rewind_outcome_label(TurnHookOutcome::Error), "error");
}

#[test]
fn rewind_domain_and_result_labels_are_stable() {
    assert_eq!(RewindDomain::Fs.as_ref(), "fs");
    assert_eq!(RewindDomain::Hunk.as_ref(), "hunk");
    assert_eq!(RewindDomain::Git.as_ref(), "git");
    assert_eq!(rewind_result_label(true), "success");
    assert_eq!(rewind_result_label(false), "failure");
}

/// The `Terminal` resource of a session's current toolset.
async fn toolset_terminal(
    toolset: &Arc<xai_grok_tools::registry::types::FinalizedToolset>,
) -> Arc<dyn xai_grok_tools::computer::types::TerminalBackend> {
    let res = toolset.resources.lock().await;
    res.get::<xai_grok_tools::types::resources::Terminal>()
        .map(|t| t.0.clone())
        .expect("toolset must carry a Terminal resource")
}

/// The background-capable toolset (execute, task-output, kill) that the restart-recovery test resolves.
pub(crate) fn background_capable_cfg() -> ToolServerConfig {
    ToolServerConfig {
        tools: vec![
            tc("GrokBuild:read_file", Some(ToolKind::Read)),
            tc("GrokBuild:run_terminal_cmd", Some(ToolKind::Execute)),
            tc(
                "GrokBuild:get_task_output",
                Some(ToolKind::BackgroundTaskAction),
            ),
            tc("GrokBuild:kill_task", Some(ToolKind::KillTaskAction)),
        ],
        behavior_preset: None,
    }
}

/// A minimal bash-kind [`TerminalRunRequest`] for `command`, writing output under `out_dir`.
///
/// [`TerminalRunRequest`]: xai_grok_tools::computer::types::TerminalRunRequest
pub(crate) fn terminal_run_request(
    command: &str,
    out_dir: &std::path::Path,
    tool_call_id: &str,
) -> xai_grok_tools::computer::types::TerminalRunRequest {
    xai_grok_tools::computer::types::TerminalRunRequest {
        command: command.to_string(),
        working_directory: out_dir.to_path_buf(),
        env: std::collections::HashMap::new(),
        timeout: std::time::Duration::from_secs(60),
        output_byte_limit: 4096,
        output_file: out_dir.join(format!("{tool_call_id}.out")),
        notification_handle: xai_grok_tools::notification::ToolNotificationHandle::noop(),
        tool_call_id: tool_call_id.to_string(),
        display_command: None,
        auto_background_on_timeout: false,
        foreground_block_budget: None,
        kind: xai_grok_tools::computer::types::TaskKind::Bash,
        owner_session_id: None,
        description: None,
    }
}

/// Start a `sleep 30` background task on `session`'s owned backend and return its handle.
pub(crate) async fn start_background_sleep(
    session: &Arc<crate::session::WorkspaceSession>,
    out_dir: &std::path::Path,
    tool_call_id: &str,
) -> xai_grok_tools::computer::types::BackgroundHandle {
    session
        .terminal_backend()
        .run_background(terminal_run_request("sleep 30", out_dir, tool_call_id))
        .await
        .expect("start background task")
}

/// Each fork owns its own fresh backend: fork teardown kills only the fork's tasks, never the parent's.
#[tokio::test]
async fn fork_session_owns_distinct_terminal_backend() {
    let handle = make_handle();
    let parent = handle.session("main").expect("main session exists");
    let fork = handle
        .fork_session(fork_cfg_with(
            "fork-backend",
            CapabilityMode::ReadWrite,
            None,
            Some("main"),
        ))
        .await
        .expect("fork succeeds");
    assert!(
        !Arc::ptr_eq(parent.terminal_backend(), fork.terminal_backend()),
        "a fork must own its own backend, not share the parent's"
    );
    assert!(
        Arc::ptr_eq(
            fork.terminal_backend(),
            &toolset_terminal(&fork.toolset()).await
        ),
        "the fork's toolset must reference the fork-owned backend"
    );
}

/// Poll `backend` with a trivial command until its actor refuses it, proving an explicit shutdown since callers still hold live `Arc`s.
pub(crate) async fn assert_backend_stops(
    backend: &Arc<dyn xai_grok_tools::computer::types::TerminalBackend>,
) {
    let out_dir = tempfile::tempdir().expect("temp dir");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let request = terminal_run_request("true", out_dir.path(), "probe");
        if backend.run(request).await.is_err() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "backend actor must stop after an explicit shutdown even with live Arcs"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// `drop_session` shuts the backend down explicitly: the actor stops even while other `Arc`s to the backend are still alive.
/// Teardown must not depend on the last toolset `Arc` dropping.
#[tokio::test]
async fn drop_session_shuts_down_terminal_backend_explicitly() {
    let handle = make_handle();
    let session = handle
        .create_session_with_config("doomed", None, None, CapabilityMode::All, None)
        .expect("create session");
    let retained_backend = session.terminal_backend().clone();
    let retained_toolset = session.toolset();
    drop(session);
    handle.drop_session("doomed", "doomed").expect("drop");
    assert_backend_stops(&retained_backend).await;
    drop(retained_toolset);
}

async fn assert_hunk_tracker_stops(tracker: &xai_hunk_tracker::HunkTrackerHandle) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !tracker.is_closed() {
        assert!(
            std::time::Instant::now() < deadline,
            "hunk-tracker actor must stop within the deadline despite live \
             handle clones"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// `drop_session` cancels the workspace-spawned hunk-tracker actor even while a leaked `HunkTrackerHandle` clone keeps its command channel open.
#[tokio::test]
async fn drop_session_cancels_workspace_spawned_hunk_tracker() {
    let handle = make_handle();
    let session = handle
        .create_session_with_config("doomed-ht", None, None, CapabilityMode::All, None)
        .expect("create session");
    let leaked_tracker = session.hunk_tracker().clone();
    assert!(
        !leaked_tracker.is_closed(),
        "precondition: the actor is alive while the session exists"
    );
    drop(session);
    handle.drop_session("doomed-ht", "doomed-ht").expect("drop");
    assert_hunk_tracker_stops(&leaked_tracker).await;
}

/// Same guarantee for the fork spawn site.
#[tokio::test]
async fn drop_session_cancels_forked_session_hunk_tracker() {
    let handle = make_handle();
    let child = handle
        .fork_session(fork_cfg_with(
            "child-ht",
            CapabilityMode::ReadWrite,
            None,
            Some("main"),
        ))
        .await
        .expect("fork should succeed");
    let leaked_tracker = child.hunk_tracker().clone();
    assert!(
        !leaked_tracker.is_closed(),
        "precondition: the actor is alive while the session exists"
    );
    drop(child);
    handle.drop_session("child-ht", "child-ht").expect("drop");
    assert_hunk_tracker_stops(&leaked_tracker).await;
}

/// The inverse guarantee: a tracker bound via `create_session_with_tracker` is externally owned, so `drop_session` must NOT cancel it.
/// The agent shares such trackers with the workspace session.
#[tokio::test]
async fn drop_session_leaves_externally_owned_hunk_tracker_alive() {
    let handle = make_handle();
    let cwd = handle.shared.root_cwd.clone();
    let (hunk_event_tx, _hunk_event_rx) = tokio::sync::mpsc::unbounded_channel();
    let owner_cancel = tokio_util::sync::CancellationToken::new();
    let tracker = HunkTrackerActor::spawn(
        "external-ht".to_string(),
        cwd.clone(),
        hunk_event_tx,
        TrackingMode::AllDirty,
        owner_cancel.clone(),
    );
    let session = handle
        .create_session_with_tracker(
            "external-ht",
            cwd,
            tracker.clone(),
            None,
            CapabilityMode::All,
        )
        .expect("create session");
    assert!(
        !tracker.is_closed(),
        "precondition: the actor is alive while the session exists"
    );
    drop(session);
    handle
        .drop_session("external-ht", "external-ht")
        .expect("drop");
    let _ = tracker.get_all_hunks().await;
    assert!(
        !tracker.is_closed(),
        "drop_session must not cancel an externally owned hunk tracker"
    );
    owner_cancel.cancel();
    assert_hunk_tracker_stops(&tracker).await;
}

/// A workspace process restart loses tasks (they are process state), and the same session id recreates cleanly on the fresh process with an empty task table.
#[tokio::test]
async fn restarted_workspace_recreates_session_and_reports_lost_task() {
    let handle_a = make_handle();
    let session_a = handle_a
        .create_session_with_config(
            "reborn",
            None,
            Some(background_capable_cfg()),
            CapabilityMode::All,
            None,
        )
        .expect("create session");
    let out_dir = tempfile::tempdir().expect("temp dir");
    let bg = start_background_sleep(&session_a, out_dir.path(), "restart-bg").await;
    assert!(
        session_a
            .terminal_backend()
            .get_task(&bg.task_id)
            .await
            .is_some(),
        "precondition: the task exists in the first process"
    );
    let handle_b = make_handle();
    let session_b = handle_b
        .create_session_with_config(
            "reborn",
            None,
            Some(background_capable_cfg()),
            CapabilityMode::All,
            None,
        )
        .expect("the session must recreate cleanly after a restart");
    assert!(
        session_b.terminal_backend().list_tasks().await.is_empty(),
        "precondition: a fresh handle must start with an empty task table"
    );
    let result = session_b
        .toolset()
        .call(
            "get_task_output",
            serde_json::json!({"task_ids": [bg.task_id.clone()]}),
            "restart-probe",
            None,
        )
        .await
        .expect("get_task_output must answer, not error");
    let xai_grok_tools::types::output::ToolOutput::TaskOutput(
        xai_tool_types::TaskOutputOutput::TaskNotFound(msg),
    ) = &result.output
    else {
        panic!("expected TaskNotFound, got: {:?}", result.output);
    };
    assert!(
        msg.contains(&format!("Task {} not found", bg.task_id)),
        "the message must name the lost task id: {msg}"
    );
    assert!(
        msg.contains("No background tasks or subagents exist in this session"),
        "the message must say the restarted session has no tasks: {msg}"
    );
    session_a.terminal_backend().kill_task(&bg.task_id).await;
}

/// The typed helpers feed the registry and the targeted counters advance.
#[test]
fn rewind_metric_helpers_record_observable_effects() {
    let capture_labels = [
        RewindDomain::Git.as_ref(),
        rewind_outcome_label(TurnHookOutcome::Cancelled),
    ];
    let restore_labels = [RewindDomain::Fs.as_ref(), rewind_result_label(true)];
    let canary_label = [rewind_outcome_label(TurnHookOutcome::Error)];
    let capture_before = REWIND_CHECKPOINT_CAPTURE_TOTAL
        .with_label_values(&capture_labels)
        .get();
    let restore_before = REWIND_RESTORE_TOTAL
        .with_label_values(&restore_labels)
        .get();
    let canary_before = REWIND_NON_COMPLETED_FINALIZE_TOTAL
        .with_label_values(&canary_label)
        .get();
    record_rewind_capture(RewindDomain::Git, TurnHookOutcome::Cancelled);
    observe_rewind_capture_duration(RewindDomain::Hunk, 0.002);
    record_rewind_restore(RewindDomain::Fs, true);
    record_rewind_restore(RewindDomain::Git, false);
    record_fs_finalize(TurnHookOutcome::Completed, 0.001);
    record_non_completed_finalize_canary(TurnHookOutcome::Error);
    assert!(
        REWIND_CHECKPOINT_CAPTURE_TOTAL
            .with_label_values(&capture_labels)
            .get()
            > capture_before,
        "capture counter must advance"
    );
    assert!(
        REWIND_RESTORE_TOTAL
            .with_label_values(&restore_labels)
            .get()
            > restore_before,
        "restore counter must advance"
    );
    assert!(
        REWIND_NON_COMPLETED_FINALIZE_TOTAL
            .with_label_values(&canary_label)
            .get()
            > canary_before,
        "canary counter must advance"
    );
}

/// The client ext-notification sink is invoked with the emitted method and params, and is no-op until installed.
#[tokio::test]
async fn client_ext_sink_receives_emitted_notification() {
    let handle = make_handle();
    assert!(!handle.has_client_ext_sink());
    handle.emit_client_ext("x.ai/noop".to_string(), serde_json::json!({}));
    let captured = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let sink_captured = captured.clone();
    handle.set_client_ext_sink(Arc::new(move |method, params| {
        sink_captured.lock().push((method, params));
    }));
    assert!(handle.has_client_ext_sink());
    handle.emit_client_ext(
        "x.ai/search/fuzzy/status".to_string(),
        serde_json::json!({"a": 1}),
    );
    let got = captured.lock();
    assert_eq!(got.len(), 1);
    let Some(first) = got.first() else {
        panic!("expected one captured emit: {got:?}");
    };
    assert_eq!(first.0, "x.ai/search/fuzzy/status");
    assert_eq!(first.1, serde_json::json!({"a": 1}));
}

/// End-to-end local streaming: open and change a fuzzy search over real files, then run the notification driver.
/// A correctly-shaped `x.ai/search/fuzzy/status` must be delivered through the sink with the match.
#[tokio::test]
async fn fuzzy_change_streams_status_through_sink() {
    use crate::file_system::TargetClientId;
    let handle = make_handle();
    let cwd = handle.root_cwd().unwrap();
    std::fs::write(cwd.join("alpha_widget.rs"), b"").unwrap();
    std::fs::write(cwd.join("beta_gadget.rs"), b"").unwrap();
    let captured = Arc::new(parking_lot::Mutex::new(Vec::<serde_json::Value>::new()));
    let sink_captured = captured.clone();
    handle.set_client_ext_sink(Arc::new(move |method, params| {
        if method == "x.ai/search/fuzzy/status" {
            sink_captured.lock().push(params);
        }
    }));
    let search_id = handle
        .fuzzy_open(
            Some(cwd.as_path()),
            None,
            false,
            Some("sess-1".into()),
            TargetClientId::None,
        )
        .await;
    let (min_gen, has_query, query_version) = handle
        .fuzzy_change(&search_id, "alpha_widget", false)
        .await
        .expect("search should exist");
    handle
        .run_fuzzy_notifications(search_id.clone(), min_gen, has_query, query_version, 50)
        .await;
    let got = captured.lock();
    assert!(
        !got.is_empty(),
        "expected at least one fuzzy status notification"
    );
    let last = got.last().unwrap();
    assert_eq!(
        last.get("sessionId").unwrap_or(&serde_json::Value::Null),
        "sess-1"
    );
    assert_eq!(
        last.get("searchId").unwrap_or(&serde_json::Value::Null),
        &serde_json::json!(search_id)
    );
    let matches = last
        .get("matches")
        .unwrap_or(&serde_json::Value::Null)
        .as_array()
        .expect("matches array");
    assert!(
        matches.iter().any(|m| m
            .get("path")
            .unwrap_or(&serde_json::Value::Null)
            .as_str()
            .is_some_and(|p| p.contains("alpha_widget"))),
        "expected alpha_widget in matches, got: {last}"
    );
}

/// Like [`make_handle`] but with `events_enabled = true` and a known `workspace_home` (the returned `TempDir`).
/// Tests can then read the per-session `events.jsonl`.
pub(crate) fn make_handle_with_events() -> (WorkspaceHandle, tempfile::TempDir) {
    let factory = Arc::new(TestSessionContextFactory::new());
    let cwd = factory.temp.path().to_path_buf();
    let config = WorkspaceConfig {
        root_cwd: cwd,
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
    };
    let home = tempfile::tempdir().unwrap();
    let handle = WorkspaceHandle::build(
        config,
        home.path().to_path_buf(),
        true,
        false,
        WorkspaceIdentity::default(),
    )
    .expect("handle construction should succeed");
    (handle, home)
}

/// Full wiring: a turn with a tool call, the volatile-config toggles, and a representative `Mcp*` event all land in the per-session `events.jsonl`.
#[tokio::test]
async fn events_jsonl_captures_turn_tool_toggle_and_mcp_variants() {
    use xai_grok_session_events::ToolOutcome;
    use xai_tool_protocol::turn_hook::{AfterTurnPayload, BeforeTurnPayload, TurnHookOutcome};
    let (handle, home) = make_handle_with_events();
    let sid = "sess-int";
    handle
        .on_before_turn(
            sid,
            &BeforeTurnPayload {
                turn_number: 7,
                model_id: "grok-4".to_owned(),
                yolo_mode: false,
                conversation_message_count: 5,
                session_relationship: "subagent".to_owned(),
                schema_version: "1.0".to_owned(),
            },
        )
        .await;
    let tracker = handle.activity_tracker();
    tracker.tool_call_started("c1", "read_file", Some(sid));
    tracker.tool_call_completed("c1", Some(sid), ToolOutcome::Success);
    handle.on_yolo_toggled(sid, true);
    handle.on_mcp_server_toggled(sid, "linear", false);
    handle.shared().session_event_writer(sid).emit(
        xai_grok_session_events::Event::McpToolCallStarted {
            server_name: "linear".into(),
            tool_name: "list_issues".into(),
            call_id: "mcp-1".into(),
            timeout_sec: 30,
        },
    );
    handle
        .on_after_turn(
            sid,
            &AfterTurnPayload {
                turn_number: 7,
                outcome: TurnHookOutcome::Completed,
                duration_ms: 1234,
                tool_call_count: 1,
                model_id: "grok-4".to_owned(),
                written_repo_paths: Vec::new(),
                cancellation_category: None,
                cancellation_context: None,
            },
        )
        .await;
    let path = home.path().join("sessions").join(sid).join("events.jsonl");
    let text = std::fs::read_to_string(&path).expect("events.jsonl must exist");
    let events: Vec<serde_json::Value> = text
        .trim()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let by_type = |t: &str| {
        events
            .iter()
            .find(|e| e.get("type").unwrap_or(&serde_json::Value::Null) == t)
            .unwrap_or_else(|| panic!("{t} event missing from events.jsonl"))
    };
    let ts = by_type("turn_started");
    assert_eq!(
        ts.get("session_id").unwrap_or(&serde_json::Value::Null),
        sid
    );
    assert_eq!(ts.get("turn_number").unwrap_or(&serde_json::Value::Null), 7);
    assert_eq!(
        ts.get("model_id").unwrap_or(&serde_json::Value::Null),
        "grok-4"
    );
    assert_eq!(
        ts.get("yolo_mode").unwrap_or(&serde_json::Value::Null),
        false
    );
    assert_eq!(
        ts.get("conversation_message_count")
            .unwrap_or(&serde_json::Value::Null),
        5
    );
    assert_eq!(
        ts.get("session_relationship")
            .unwrap_or(&serde_json::Value::Null),
        "subagent"
    );
    assert_eq!(
        ts.get("schema_version").unwrap_or(&serde_json::Value::Null),
        "1.0"
    );
    assert_eq!(
        by_type("tool_started")
            .get("tool_name")
            .unwrap_or(&serde_json::Value::Null),
        "read_file"
    );
    let tc = by_type("tool_completed");
    assert_eq!(
        tc.get("tool_name").unwrap_or(&serde_json::Value::Null),
        "read_file"
    );
    assert_eq!(
        tc.get("outcome").unwrap_or(&serde_json::Value::Null),
        "success"
    );
    assert_eq!(
        by_type("yolo_toggled")
            .get("enabled")
            .unwrap_or(&serde_json::Value::Null),
        true
    );
    let mcp_toggle = by_type("mcp_server_toggled");
    assert_eq!(
        mcp_toggle
            .get("server_name")
            .unwrap_or(&serde_json::Value::Null),
        "linear"
    );
    assert_eq!(
        mcp_toggle
            .get("enabled")
            .unwrap_or(&serde_json::Value::Null),
        false
    );
    let mcp_call = by_type("mcp_tool_call_started");
    assert_eq!(
        mcp_call
            .get("server_name")
            .unwrap_or(&serde_json::Value::Null),
        "linear"
    );
    assert_eq!(
        mcp_call
            .get("tool_name")
            .unwrap_or(&serde_json::Value::Null),
        "list_issues"
    );
    assert_eq!(
        by_type("turn_ended")
            .get("outcome")
            .unwrap_or(&serde_json::Value::Null),
        "completed"
    );
    let pos = |t: &str| {
        events
            .iter()
            .position(|e| e.get("type").unwrap_or(&serde_json::Value::Null) == t)
            .unwrap()
    };
    assert!(
        pos("turn_started") < pos("tool_started"),
        "turn_started must precede tool_started"
    );
    assert!(
        pos("tool_completed") < pos("turn_ended"),
        "tool_completed must precede turn_ended"
    );
}

/// Before-turn hooks sync YOLO state into the session and no-op for unknown sessions.
#[tokio::test]
async fn before_turn_hooks_sync_session_yolo_mode() {
    use xai_tool_protocol::turn_hook::BeforeTurnPayload;
    let handle = make_handle();
    let session = handle.session("main").expect("main session");
    assert!(!session.yolo_mode(), "fail-closed default");
    handle
        .on_before_turn(
            "main",
            &BeforeTurnPayload {
                turn_number: 1,
                model_id: "grok-4".to_owned(),
                yolo_mode: true,
                ..Default::default()
            },
        )
        .await;
    assert!(session.yolo_mode(), "on_before_turn must sync yolo on");
    handle
        .on_before_turn(
            "main",
            &BeforeTurnPayload {
                turn_number: 2,
                model_id: "grok-4".to_owned(),
                yolo_mode: false,
                ..Default::default()
            },
        )
        .await;
    assert!(!session.yolo_mode(), "on_before_turn must sync yolo off");
    handle
        .on_before_turn(
            "never-bound",
            &BeforeTurnPayload {
                turn_number: 1,
                model_id: "grok-4".to_owned(),
                yolo_mode: true,
                ..Default::default()
            },
        )
        .await;
}

/// YOLO transitions emit `yolo_toggled` in events.jsonl; repeats don't.
#[tokio::test]
async fn before_turn_yolo_transition_emits_yolo_toggled_event() {
    use xai_tool_protocol::turn_hook::BeforeTurnPayload;
    let (handle, home) = make_handle_with_events();
    let sid = "sess-yolo";
    let _session = handle
        .create_session_with_config(sid, None, None, CapabilityMode::All, None)
        .expect("create session");
    for (turn, yolo) in [(1, true), (2, true), (3, false)] {
        handle
            .on_before_turn(
                sid,
                &BeforeTurnPayload {
                    turn_number: turn,
                    model_id: "grok-4".to_owned(),
                    yolo_mode: yolo,
                    ..Default::default()
                },
            )
            .await;
    }
    let path = home.path().join("sessions").join(sid).join("events.jsonl");
    let text = std::fs::read_to_string(&path).expect("events.jsonl must exist");
    let toggles: Vec<bool> = text
        .trim()
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|e| e.get("type").unwrap_or(&serde_json::Value::Null) == "yolo_toggled")
        .map(|e| {
            e.get("enabled")
                .unwrap_or(&serde_json::Value::Null)
                .as_bool()
                .unwrap()
        })
        .collect();
    assert_eq!(
        toggles,
        vec![true, false],
        "exactly one toggle per transition (turn 2 repeats true → no re-emit)"
    );
    let turn_yolo: Vec<bool> = text
        .trim()
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|e| e.get("type").unwrap_or(&serde_json::Value::Null) == "turn_started")
        .map(|e| {
            e.get("yolo_mode")
                .unwrap_or(&serde_json::Value::Null)
                .as_bool()
                .unwrap()
        })
        .collect();
    assert_eq!(
        turn_yolo,
        vec![true, true, false],
        "turn_started must carry the per-turn yolo state"
    );
}

/// Flag-off preservation: `WorkspaceHandle::new` resolves `events_enabled` from the (unset) env var, so the whole emission path must stay a noop.
#[tokio::test]
async fn events_disabled_keeps_noop_and_writes_nothing() {
    use xai_grok_session_events::ToolOutcome;
    use xai_tool_protocol::turn_hook::{AfterTurnPayload, BeforeTurnPayload, TurnHookOutcome};
    let handle = make_handle();
    assert!(
        !handle.shared().events_enabled,
        "test precondition: events must be disabled"
    );
    let sid = "main";
    handle
        .on_before_turn(
            sid,
            &BeforeTurnPayload {
                turn_number: 1,
                model_id: "grok-4".to_owned(),
                yolo_mode: false,
                conversation_message_count: 0,
                session_relationship: "primary".to_owned(),
                schema_version: "1.0".to_owned(),
            },
        )
        .await;
    let tracker = handle.activity_tracker();
    tracker.tool_call_started("c1", "read_file", Some(sid));
    tracker.tool_call_completed("c1", Some(sid), ToolOutcome::Success);
    handle.on_yolo_toggled(sid, true);
    handle.on_mcp_server_toggled(sid, "linear", true);
    handle
        .on_after_turn(
            sid,
            &AfterTurnPayload {
                turn_number: 1,
                outcome: TurnHookOutcome::Completed,
                duration_ms: 1,
                tool_call_count: 1,
                model_id: "grok-4".to_owned(),
                written_repo_paths: Vec::new(),
                cancellation_category: None,
                cancellation_context: None,
            },
        )
        .await;
    assert!(
        handle.shared().session_event_writers.is_empty(),
        "flag-off must not cache any session writer (EventWriter::noop preserved)"
    );
    let sessions_dir = handle.shared().workspace_home().join("sessions");
    assert!(
        !sessions_dir.exists(),
        "flag-off must not create the sessions dir or any events.jsonl"
    );
}

/// `on_session_ended` must evict the session's `events.jsonl` writer from the shared map (releasing the open file descriptor).
/// Events already written to disk must survive.
#[tokio::test]
async fn session_end_evicts_event_writer_without_data_loss() {
    use xai_tool_protocol::turn_hook::BeforeTurnPayload;
    let (handle, home) = make_handle_with_events();
    let sid = "sess-evict";
    handle
        .on_before_turn(
            sid,
            &BeforeTurnPayload {
                turn_number: 1,
                model_id: "grok-4".to_owned(),
                yolo_mode: false,
                conversation_message_count: 0,
                session_relationship: "primary".to_owned(),
                schema_version: "1.0".to_owned(),
            },
        )
        .await;
    assert!(
        handle.shared().session_event_writers.contains_key(sid),
        "writer must be cached after the turn opens it"
    );
    let path = home.path().join("sessions").join(sid).join("events.jsonl");
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(
        before.contains("turn_started"),
        "TurnStarted must be persisted before eviction"
    );
    handle.on_session_ended(sid);
    assert!(
        !handle.shared().session_event_writers.contains_key(sid),
        "writer must be evicted from the map on session end (fd released)"
    );
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        before, after,
        "evicting the writer must not lose already-written events"
    );
}

/// The single mapping from `TurnHookOutcome` to `TurnOutcomeLabel` used by `on_after_turn` must be exhaustive and stable.
#[test]
fn turn_outcome_label_maps_every_variant() {
    use xai_grok_session_events::TurnOutcomeLabel;
    use xai_tool_protocol::turn_hook::TurnHookOutcome;
    assert!(matches!(
        turn_outcome_label(TurnHookOutcome::Completed),
        TurnOutcomeLabel::Completed
    ));
    assert!(matches!(
        turn_outcome_label(TurnHookOutcome::Cancelled),
        TurnOutcomeLabel::Cancelled
    ));
    assert!(matches!(
        turn_outcome_label(TurnHookOutcome::Error),
        TurnOutcomeLabel::Error
    ));
}

pub(crate) fn fork_cfg_with(
    agent_id: &str,
    capability: CapabilityMode,
    tool_config: Option<ToolServerConfig>,
    parent: Option<&str>,
) -> AgentSessionConfig {
    let mut c = AgentSessionConfig::new(agent_id);
    c.capability_mode = capability;
    c.tool_config = tool_config;
    c.parent_session_id = parent.map(|p| p.to_owned());
    c
}

/// `WorkspaceHandle::new` must use an ephemeral temp `workspace_home`.
#[tokio::test]
async fn new_defaults_to_ephemeral_home() {
    let handle = make_handle();
    let shared = handle.shared();
    let home = shared.workspace_home();
    assert!(
        home.starts_with(std::env::temp_dir()),
        "default workspace_home must live under the temp dir, got {}",
        home.display()
    );
    assert_ne!(
        home,
        resolve_workspace_home(),
        "default construction must NOT use the real $GROK_WORKSPACE_HOME"
    );
}

/// Accessors expose the threaded identity through `new_minimal`.
#[tokio::test]
async fn shared_accessors_expose_identity() {
    let identity = crate::WorkspaceIdentity::new(
        "user-7",
        Some("Team".to_string()),
        Some("team-7".to_string()),
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let handle =
        WorkspaceHandle::new_minimal(dir.path().to_path_buf(), identity, true).expect("minimal");
    let shared = handle.shared();
    assert_eq!(shared.identity().user_id, "user-7");
    assert!(shared.identity().is_team());
    assert_eq!(shared.identity().team_id().as_deref(), Some("team-7"));
}

#[tokio::test]
async fn fork_session_inherits_parent_tool_config_when_none() {
    let handle = make_handle();
    let parent = handle.session("main").expect("main session present");
    let parent_baseline = parent.effective_tool_config();
    let parent_ids: Vec<String> = parent_baseline.tools.iter().map(|t| t.id.clone()).collect();
    let child = handle
        .fork_session(fork_cfg_with(
            "child",
            CapabilityMode::ReadWrite,
            None,
            Some("main"),
        ))
        .await
        .expect("fork should succeed");
    let child_baseline = child.effective_tool_config();
    let child_ids: Vec<String> = child_baseline.tools.iter().map(|t| t.id.clone()).collect();
    assert_eq!(child_ids, parent_ids);
    let new_parent_baseline = ToolServerConfig {
        tools: vec![tc("GrokBuild:read_file", Some(ToolKind::Read))],
        behavior_preset: None,
    };
    let factory = handle.shared.session_factory.clone();
    let (eff, ts, _backend) = resolve_session_toolset(
        new_parent_baseline,
        parent.capability_mode(),
        &[],
        &[],
        parent.cwd().to_path_buf(),
        parent.session_env().clone(),
        "main",
        factory.as_ref(),
        None,
        None,
        None,
    )
    .expect("re-resolve should succeed");
    parent.replace(Arc::new(eff), ts);
    let child_after: Vec<String> = child
        .effective_tool_config()
        .tools
        .iter()
        .map(|t| t.id.clone())
        .collect();
    assert_eq!(
        child_after, child_ids,
        "child baseline must not change when parent is mutated"
    );
}

#[tokio::test]
async fn fork_session_uses_explicit_tool_config_when_provided() {
    let handle = make_handle();
    let custom = ToolServerConfig {
        tools: vec![
            tc("GrokBuild:read_file", Some(ToolKind::Read)),
            tc("GrokBuild:list_dir", Some(ToolKind::ListDir)),
        ],
        behavior_preset: None,
    };
    let child = handle
        .fork_session(fork_cfg_with(
            "explicit",
            CapabilityMode::ReadWrite,
            Some(custom.clone()),
            Some("main"),
        ))
        .await
        .expect("fork should succeed");
    let baseline_ids: Vec<String> = child
        .effective_tool_config()
        .tools
        .iter()
        .map(|t| t.id.clone())
        .collect();
    let custom_ids: Vec<String> = custom.tools.iter().map(|t| t.id.clone()).collect();
    assert_eq!(baseline_ids, custom_ids);
}

#[tokio::test]
async fn fork_session_uses_main_session_when_parent_session_id_is_none() {
    let handle = make_handle();
    let marker_config = ToolServerConfig {
        tools: vec![tc("GrokBuild:read_file", Some(ToolKind::Read))],
        behavior_preset: None,
    };
    let main = handle.session("main").expect("main present");
    let factory = handle.shared.session_factory.clone();
    let (eff, ts, _backend) = resolve_session_toolset(
        marker_config,
        main.capability_mode(),
        &[],
        &[],
        main.cwd().to_path_buf(),
        main.session_env().clone(),
        "main",
        factory.as_ref(),
        None,
        None,
        None,
    )
    .expect("re-resolve should succeed");
    main.replace(Arc::new(eff), ts);
    let child = handle
        .fork_session(fork_cfg_with(
            "child",
            CapabilityMode::ReadWrite,
            None,
            Some("main"),
        ))
        .await
        .expect("fork should succeed");
    let baseline_ids: Vec<String> = child
        .effective_tool_config()
        .tools
        .iter()
        .map(|t| t.id.clone())
        .collect();
    assert_eq!(baseline_ids, vec!["GrokBuild:read_file".to_string()]);
}

#[tokio::test]
async fn fork_session_all_child_drops_root_only_tools() {
    let handle = make_handle();
    let mut custom = tc("GrokBuild:grep", None);
    custom.name_override = Some("custom_kindless".to_owned());
    let config = ToolServerConfig {
        tools: vec![
            tc("GrokBuild:read_file", Some(ToolKind::Read)),
            custom,
            tc("GrokBuild:list_dir", Some(ToolKind::ActiveAgentMessage)),
            tc("GrokBuild:send_subagent_message", None),
        ],
        behavior_preset: None,
    };
    let child = handle
        .fork_session(fork_cfg_with(
            "all-child",
            CapabilityMode::All,
            Some(config),
            Some("main"),
        ))
        .await
        .expect("All child fork should succeed");
    let effective_config = child.effective_tool_config();
    let ids: Vec<&str> = effective_config
        .tools
        .iter()
        .map(|tool| tool.id.as_str())
        .collect();
    assert_eq!(ids, ["GrokBuild:read_file", "GrokBuild:grep"]);
    let Some(tool1) = effective_config.tools.get(1) else {
        panic!("expected second tool: {:?}", effective_config.tools);
    };
    assert_eq!(
        (tool1.name_override.as_deref(), tool1.kind),
        (Some("custom_kindless"), None)
    );
}

#[tokio::test]
async fn fork_session_uses_named_parent_when_parent_session_id_is_set() {
    let handle = make_handle();
    let custom = ToolServerConfig {
        tools: vec![tc("GrokBuild:read_file", Some(ToolKind::Read))],
        behavior_preset: None,
    };
    handle
        .fork_session(fork_cfg_with(
            "intermediate",
            CapabilityMode::ReadWrite,
            Some(custom.clone()),
            Some("main"),
        ))
        .await
        .expect("intermediate fork should succeed");
    let leaf = handle
        .fork_session(fork_cfg_with(
            "leaf",
            CapabilityMode::ReadWrite,
            None,
            Some("intermediate"),
        ))
        .await
        .expect("leaf fork should succeed");
    let baseline_ids: Vec<String> = leaf
        .effective_tool_config()
        .tools
        .iter()
        .map(|t| t.id.clone())
        .collect();
    let custom_ids: Vec<String> = custom.tools.iter().map(|t| t.id.clone()).collect();
    assert_eq!(baseline_ids, custom_ids);
}

#[test]
fn fork_session_concurrent_same_id_only_one_winner() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(8)
        .enable_all()
        .build()
        .expect("runtime");
    let _g = rt.enter();
    let handle = Arc::new(make_handle());
    let mut handles = vec![];
    for _ in 0..16 {
        let h = handle.clone();
        let g = rt.handle().clone();
        handles.push(std::thread::spawn(move || {
            g.block_on(h.fork_session({
                let mut c = AgentSessionConfig::new("racer");
                c.parent_session_id = Some("main".into());
                c
            }))
        }));
    }
    let mut wins = 0;
    let mut losses = 0;
    for jh in handles {
        let res = jh.join().expect("thread panic");
        match res {
            Ok(_) => wins += 1,
            Err(WorkspaceError::SessionAlreadyExists(id)) => {
                assert_eq!(id, "racer");
                losses += 1;
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    assert_eq!(wins, 1, "exactly one fork must succeed");
    assert_eq!(losses, 15, "the other 15 must see SessionAlreadyExists");
}

#[tokio::test]
async fn fork_session_empty_agent_id_rejected() {
    let handle = make_handle();
    let err = handle
        .fork_session({
            let mut c = AgentSessionConfig::new("");
            c.parent_session_id = Some("main".into());
            c
        })
        .await
        .expect_err("empty agent_id must error");
    assert!(matches!(err, WorkspaceError::EmptyAgentId), "got {err:?}");
}

#[tokio::test]
async fn fork_session_capability_widening_rejected() {
    let handle = make_handle();
    handle
        .fork_session(fork_cfg_with(
            "ro",
            CapabilityMode::ReadOnly,
            None,
            Some("main"),
        ))
        .await
        .expect("readonly fork ok");
    let err = handle
        .fork_session(fork_cfg_with(
            "widen",
            CapabilityMode::All,
            None,
            Some("ro"),
        ))
        .await
        .expect_err("widening must error");
    assert!(
        matches!(
            err,
            WorkspaceError::CapabilityWidening {
                parent: CapabilityMode::ReadOnly,
                child: CapabilityMode::All
            }
        ),
        "got {err:?}"
    );
}

#[tokio::test]
async fn fork_session_rejected_while_draining() {
    let handle = make_handle();
    handle.activity_tracker().set_draining();
    let err = handle
        .fork_session(fork_cfg_with(
            "child",
            CapabilityMode::ReadWrite,
            None,
            Some("main"),
        ))
        .await
        .expect_err("fork must be rejected while draining");
    assert!(matches!(err, WorkspaceError::ShuttingDown), "got {err:?}");
}

#[tokio::test]
async fn fork_session_capability_widening_readwrite_to_execute_rejected() {
    let handle = make_handle();
    handle
        .fork_session(fork_cfg_with(
            "rw",
            CapabilityMode::ReadWrite,
            None,
            Some("main"),
        ))
        .await
        .expect("rw fork ok");
    let err = handle
        .fork_session(fork_cfg_with(
            "exe",
            CapabilityMode::Execute,
            None,
            Some("rw"),
        ))
        .await
        .expect_err("incomparable widen must error");
    assert!(matches!(err, WorkspaceError::CapabilityWidening { .. }));
}

#[tokio::test]
async fn fork_session_max_depth_rejected_when_budget_zero() {
    let handle = make_handle();
    let mut cfg = AgentSessionConfig::new("budgeted");
    cfg.parent_session_id = Some("main".into());
    cfg.max_depth = 0;
    let child = handle.fork_session(cfg).await.expect("budgeted fork ok");
    assert_eq!(child.fork_budget(), 0);
    let err = handle
        .fork_session(fork_cfg_with(
            "grandchild",
            CapabilityMode::ReadWrite,
            None,
            Some("budgeted"),
        ))
        .await
        .expect_err("further fork must error");
    assert!(matches!(err, WorkspaceError::MaxDepthExceeded { .. }));
}

#[tokio::test]
async fn fork_session_parent_session_not_found_errors() {
    let handle = make_handle();
    let mut cfg = AgentSessionConfig::new("orphan");
    cfg.parent_session_id = Some("ghost".into());
    let err = handle
        .fork_session(cfg)
        .await
        .expect_err("missing parent must error");
    match err {
        WorkspaceError::ParentSessionNotFound(id) => assert_eq!(id, "ghost"),
        other => panic!("unexpected: {other:?}"),
    }
}

#[tokio::test]
async fn fork_session_finalize_error_propagated() {
    let handle = make_handle();
    let bad = ToolServerConfig {
        tools: vec![tc("DoesNotExist:nope", Some(ToolKind::Read))],
        behavior_preset: None,
    };
    let cfg = fork_cfg_with("bogus", CapabilityMode::ReadOnly, Some(bad), Some("main"));
    let err = handle
        .fork_session(cfg)
        .await
        .expect_err("bogus id must error");
    assert!(matches!(err, WorkspaceError::Finalize(_)), "got {err:?}");
}

#[tokio::test]
async fn fork_session_extra_env_layered_on_parent() {
    let handle = make_handle();
    let mut intermediate_cfg = AgentSessionConfig::new("parent_env");
    intermediate_cfg
        .extra_env
        .insert("INHERITED".into(), "from_parent".into());
    intermediate_cfg
        .extra_env
        .insert("OVERRIDDEN".into(), "old_value".into());
    intermediate_cfg.parent_session_id = Some("main".into());
    let parent = handle
        .fork_session(intermediate_cfg)
        .await
        .expect("parent ok");
    assert_eq!(
        parent.session_env().get("INHERITED").map(String::as_str),
        Some("from_parent")
    );
    let mut child_cfg = AgentSessionConfig::new("child_env");
    child_cfg.parent_session_id = Some("parent_env".into());
    child_cfg
        .extra_env
        .insert("OVERRIDDEN".into(), "new_value".into());
    child_cfg
        .extra_env
        .insert("CHILD_ONLY".into(), "yes".into());
    let child = handle.fork_session(child_cfg).await.expect("child ok");
    assert_eq!(
        child.session_env().get("INHERITED").map(String::as_str),
        Some("from_parent"),
        "parent var must be inherited"
    );
    assert_eq!(
        child.session_env().get("OVERRIDDEN").map(String::as_str),
        Some("new_value"),
        "extra_env must override parent var"
    );
    assert_eq!(
        child.session_env().get("CHILD_ONLY").map(String::as_str),
        Some("yes"),
        "extra_env must add new var"
    );
}

#[tokio::test]
async fn fork_session_cwd_override_used_when_set() {
    let handle = make_handle();
    let alt = std::env::temp_dir().join("xai-grok-workspace-test-cwd-override");
    std::fs::create_dir_all(&alt).expect("create alt cwd");
    let mut cfg = AgentSessionConfig::new("cwdchild");
    cfg.cwd_override = Some(alt.clone());
    cfg.parent_session_id = Some("main".into());
    let child = handle.fork_session(cfg).await.expect("ok");
    assert_eq!(child.cwd(), alt);
}

#[tokio::test]
async fn fork_session_inheritance_arc_distinct() {
    let handle = make_handle();
    let main = handle.session("main").expect("main");
    let child = handle
        .fork_session({
            let mut c = AgentSessionConfig::new("kid");
            c.parent_session_id = Some("main".into());
            c
        })
        .await
        .expect("ok");
    assert!(
        !Arc::ptr_eq(
            &main.effective_tool_config(),
            &child.effective_tool_config()
        ),
        "child must hold its own Arc<ToolServerConfig>"
    );
    assert!(
        !Arc::ptr_eq(&main.toolset(), &child.toolset()),
        "child must hold its own Arc<FinalizedToolset>"
    );
}

#[tokio::test]
async fn fork_session_empty_baseline_tools_succeeds() {
    let handle = make_handle();
    let empty = ToolServerConfig {
        tools: vec![],
        behavior_preset: None,
    };
    let child = handle
        .fork_session(fork_cfg_with(
            "empty",
            CapabilityMode::ReadOnly,
            Some(empty),
            Some("main"),
        ))
        .await
        .expect("empty tool set is valid");
    assert!(child.toolset().tool_definitions().is_empty());
}

#[tokio::test]
async fn hook_registry_empty_when_no_sources() {
    let handle = make_handle();
    let registry = handle.hook_registry();
    assert!(registry.is_empty(), "no sources => empty registry");
    assert!(
        handle.hook_load_errors().is_empty(),
        "no sources => no errors"
    );
}

#[tokio::test]
async fn hook_registry_loads_from_settings_file() {
    let factory = Arc::new(TestSessionContextFactory::new());
    let cwd = factory.temp.path().to_path_buf();
    let settings_path = cwd.join("claude_settings.json");
    std::fs::write(
        &settings_path,
        r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"echo ok"}]}]}}"#,
    )
    .expect("write settings");
    let config = WorkspaceConfig {
        root_cwd: cwd,
        default_tool_config: baseline_config(),
        respect_gitignore: false,
        memory_config: None,
        event_buffer_capacity: DEFAULT_EVENT_BUFFER_CAPACITY,
        session_factory: factory,
        hook_global_sources: vec![HookSourceConfig::SettingsFile(settings_path)],
        hook_project_sources: vec![],
        skills_config: Default::default(),
        plugin_discovery_config: Default::default(),
        project_lsp_trusted: true,
        confine_fs_to_workspace_root: false,
    };
    let handle = WorkspaceHandle::new(config).expect("ok");
    let registry = handle.hook_registry();
    assert!(!registry.is_empty(), "settings file should yield hooks");
    assert!(handle.hook_load_errors().is_empty());
}

#[tokio::test]
async fn hook_registry_loads_from_directory() {
    let factory = Arc::new(TestSessionContextFactory::new());
    let cwd = factory.temp.path().to_path_buf();
    let hooks_dir = cwd.join("hooks");
    std::fs::create_dir_all(&hooks_dir).expect("mkdir");
    std::fs::write(
        hooks_dir.join("my_hook.json"),
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo hi"}]}]}}"#,
    )
    .expect("write hook file");
    let config = WorkspaceConfig {
        root_cwd: cwd,
        default_tool_config: baseline_config(),
        respect_gitignore: false,
        memory_config: None,
        event_buffer_capacity: DEFAULT_EVENT_BUFFER_CAPACITY,
        session_factory: factory,
        hook_global_sources: vec![],
        hook_project_sources: vec![HookSourceConfig::Directory(hooks_dir)],
        skills_config: Default::default(),
        plugin_discovery_config: Default::default(),
        project_lsp_trusted: true,
        confine_fs_to_workspace_root: false,
    };
    let handle = WorkspaceHandle::new(config).expect("ok");
    let registry = handle.hook_registry();
    assert!(!registry.is_empty(), "directory source should yield hooks");
}

#[tokio::test]
async fn hook_registry_snapshot_is_disconnected() {
    let handle = make_handle();
    let snap1 = handle.hook_registry();
    assert!(snap1.is_empty());
    {
        let spec = xai_grok_hooks::config::HookSpec {
            name: "injected".into(),
            event: xai_grok_hooks::event::HookEventName::SessionStart,
            handler_type: xai_grok_hooks::config::HandlerType::Command,
            configured_matcher: None,
            matcher: None,
            enabled: true,
            command: Some("echo injected".into()),
            command_raw: Some("echo injected".into()),
            url: None,
            url_raw: None,
            timeout_ms: 10_000,
            source_dir: std::path::PathBuf::from("/tmp"),
            extra_env: std::collections::HashMap::new(),
            layer: xai_grok_hooks::config::HookProvenance::File,
        };
        handle.shared.hook_registry.write().append_specs(vec![spec]);
    }
    assert!(snap1.is_empty(), "snapshot must not see live mutations");
    let snap2 = handle.hook_registry();
    assert!(!snap2.is_empty(), "fresh snapshot must see mutation");
}

#[tokio::test]
async fn hook_load_errors_reported_for_bad_file() {
    let factory = Arc::new(TestSessionContextFactory::new());
    let cwd = factory.temp.path().to_path_buf();
    let bad_path = cwd.join("bad_settings.json");
    std::fs::write(&bad_path, "NOT VALID JSON").expect("write bad file");
    let config = WorkspaceConfig {
        root_cwd: cwd,
        default_tool_config: baseline_config(),
        respect_gitignore: false,
        memory_config: None,
        event_buffer_capacity: DEFAULT_EVENT_BUFFER_CAPACITY,
        session_factory: factory,
        hook_global_sources: vec![HookSourceConfig::SettingsFile(bad_path)],
        hook_project_sources: vec![],
        skills_config: Default::default(),
        plugin_discovery_config: Default::default(),
        project_lsp_trusted: true,
        confine_fs_to_workspace_root: false,
    };
    let handle = WorkspaceHandle::new(config).expect("construction must still succeed");
    assert!(
        !handle.hook_load_errors().is_empty(),
        "bad JSON must produce load errors"
    );
}

#[tokio::test]
async fn hook_registry_global_and_project_sources_merge() {
    let factory = Arc::new(TestSessionContextFactory::new());
    let cwd = factory.temp.path().to_path_buf();
    let global_settings = cwd.join("global.json");
    std::fs::write(
        &global_settings,
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo global"}]}]}}"#,
    )
    .expect("write");
    let project_settings = cwd.join("project.json");
    std::fs::write(
        &project_settings,
        r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"echo project"}]}]}}"#,
    )
    .expect("write");
    let config = WorkspaceConfig {
        root_cwd: cwd,
        default_tool_config: baseline_config(),
        respect_gitignore: false,
        memory_config: None,
        event_buffer_capacity: DEFAULT_EVENT_BUFFER_CAPACITY,
        session_factory: factory,
        hook_global_sources: vec![HookSourceConfig::SettingsFile(global_settings)],
        hook_project_sources: vec![HookSourceConfig::SettingsFile(project_settings)],
        skills_config: Default::default(),
        plugin_discovery_config: Default::default(),
        project_lsp_trusted: true,
        confine_fs_to_workspace_root: false,
    };
    let handle = WorkspaceHandle::new(config).expect("ok");
    let registry = handle.hook_registry();
    assert_eq!(registry.len(), 2, "both sources must contribute hooks");
}

#[tokio::test]
async fn hook_registry_missing_source_is_non_fatal() {
    let factory = Arc::new(TestSessionContextFactory::new());
    let cwd = factory.temp.path().to_path_buf();
    let missing = cwd.join("does_not_exist.json");
    let config = WorkspaceConfig {
        root_cwd: cwd,
        default_tool_config: baseline_config(),
        respect_gitignore: false,
        memory_config: None,
        event_buffer_capacity: DEFAULT_EVENT_BUFFER_CAPACITY,
        session_factory: factory,
        hook_global_sources: vec![HookSourceConfig::SettingsFile(missing)],
        hook_project_sources: vec![],
        skills_config: Default::default(),
        plugin_discovery_config: Default::default(),
        project_lsp_trusted: true,
        confine_fs_to_workspace_root: false,
    };
    let handle = WorkspaceHandle::new(config).expect("must not panic on missing source");
    assert!(handle.hook_registry().is_empty());
    assert!(
        handle.hook_load_errors().is_empty(),
        "missing file should not produce errors"
    );
}

#[tokio::test]
async fn hook_registry_empty_directory_yields_empty_registry() {
    let factory = Arc::new(TestSessionContextFactory::new());
    let cwd = factory.temp.path().to_path_buf();
    let empty_dir = cwd.join("empty_hooks");
    std::fs::create_dir_all(&empty_dir).expect("mkdir");
    let config = WorkspaceConfig {
        root_cwd: cwd,
        default_tool_config: baseline_config(),
        respect_gitignore: false,
        memory_config: None,
        event_buffer_capacity: DEFAULT_EVENT_BUFFER_CAPACITY,
        session_factory: factory,
        hook_global_sources: vec![],
        hook_project_sources: vec![HookSourceConfig::Directory(empty_dir)],
        skills_config: Default::default(),
        plugin_discovery_config: Default::default(),
        project_lsp_trusted: true,
        confine_fs_to_workspace_root: false,
    };
    let handle = WorkspaceHandle::new(config).expect("ok");
    assert!(handle.hook_registry().is_empty());
    assert!(handle.hook_load_errors().is_empty());
}

#[tokio::test]
async fn resolve_service_path_normal() {
    let handle = make_handle();
    let root = handle.root_cwd().unwrap();
    let canonical_root = handle.canonical_root().await.unwrap();
    let resolved = handle
        .resolve_service_path("src/main.rs", &canonical_root)
        .await
        .expect("normal path should resolve");
    assert_eq!(resolved, root.join("src/main.rs"));
}

#[tokio::test]
async fn resolve_service_path_rejects_empty() {
    let handle = make_handle();
    let canonical_root = handle.canonical_root().await.unwrap();
    let err = handle
        .resolve_service_path("", &canonical_root)
        .await
        .expect_err("empty path must be rejected");
    let msg = format!("{err}");
    assert!(
        msg.contains("empty path"),
        "error should mention empty path: {msg}"
    );
}

#[tokio::test]
async fn resolve_service_path_rejects_absolute_outside_root() {
    let handle = make_handle();
    let canonical_root = handle.canonical_root().await.unwrap();
    let err = handle
        .resolve_service_path("/etc/passwd", &canonical_root)
        .await
        .expect_err("absolute path outside root must be rejected");
    let msg = format!("{err}");
    assert!(
        msg.contains("escapes workspace root"),
        "error should mention escape: {msg}"
    );
}

#[tokio::test]
async fn resolve_service_path_accepts_absolute_within_root() {
    let handle = make_handle();
    let root = handle.root_cwd().unwrap();
    let canonical_root = handle.canonical_root().await.unwrap();
    let rel = handle
        .resolve_service_path("src/main.rs", &canonical_root)
        .await
        .expect("relative path should resolve");
    let abs_input = root.join("src/main.rs");
    let abs = handle
        .resolve_service_path(abs_input.to_str().expect("utf-8 path"), &canonical_root)
        .await
        .expect("absolute path within root should resolve");
    assert_eq!(abs, rel);
}

#[tokio::test]
async fn resolve_service_path_rejects_escape() {
    let handle = make_handle();
    let canonical_root = handle.canonical_root().await.unwrap();
    let err = handle
        .resolve_service_path("../../etc/passwd", &canonical_root)
        .await
        .expect_err("escape path must be rejected");
    let msg = format!("{err}");
    assert!(
        msg.contains("path escapes workspace root"),
        "error should mention escape: {msg}"
    );
}

#[tokio::test]
async fn resolve_service_path_allows_dotdot_within_root() {
    let handle = make_handle();
    let root = handle.root_cwd().unwrap();
    let canonical_root = handle.canonical_root().await.unwrap();
    let resolved = handle
        .resolve_service_path("src/../lib.rs", &canonical_root)
        .await
        .expect("dotdot within root should resolve");
    assert_eq!(resolved, root.join("lib.rs"));
}

#[tokio::test]
async fn resolve_service_path_rejects_symlink_escape() {
    let handle = make_handle();
    let root = handle.root_cwd().unwrap();
    let canonical_root = handle.canonical_root().await.unwrap();
    let outside = tempfile::tempdir().expect("create outside dir");
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "top secret").expect("write secret");
    let link_path = root.join("escape_link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), &link_path).expect("create symlink");
    #[cfg(not(unix))]
    {
        return;
    }
    let err = handle
        .resolve_service_path("escape_link/secret.txt", &canonical_root)
        .await
        .expect_err("symlink escape must be rejected");
    let msg = format!("{err}");
    assert!(
        msg.contains("symlink escape"),
        "error should mention symlink escape: {msg}"
    );
}

/// A *dangling* leaf symlink (target missing, outside root) must be rejected.
#[tokio::test]
#[cfg(unix)]
async fn resolve_service_path_rejects_dangling_symlink_escape() {
    let handle = make_handle();
    let root = handle.root_cwd().unwrap();
    let canonical_root = handle.canonical_root().await.unwrap();
    let outside = tempfile::tempdir().expect("create outside dir");
    std::os::unix::fs::symlink(outside.path().join("new.txt"), root.join("lnk"))
        .expect("create symlink");
    let err = handle
        .resolve_service_path("lnk", &canonical_root)
        .await
        .expect_err("dangling symlink escape must be rejected");
    assert!(
        format!("{err}").contains("symlink escape"),
        "error should mention symlink escape: {err}"
    );
}

/// A multi-hop chain of dangling in-root links ending outside the root must be followed and rejected.
#[tokio::test]
#[cfg(unix)]
async fn resolve_service_path_rejects_dangling_symlink_chain() {
    let handle = make_handle();
    let root = handle.root_cwd().unwrap();
    let canonical_root = handle.canonical_root().await.unwrap();
    let outside = tempfile::tempdir().expect("outside");
    for i in 0..3 {
        std::os::unix::fs::symlink(
            root.join(format!("lnk{}", i + 1)),
            root.join(format!("lnk{i}")),
        )
        .expect("chain link");
    }
    std::os::unix::fs::symlink(outside.path().join("x"), root.join("lnk3")).expect("tail link");
    let err = handle
        .resolve_service_path("lnk0", &canonical_root)
        .await
        .expect_err("dangling symlink chain escaping root must be rejected");
    assert!(
        format!("{err}").contains("symlink escape")
            || format!("{err}").contains("unresolved symlink chain"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn resolve_service_path_nested_subdir() {
    let handle = make_handle();
    let root = handle.root_cwd().unwrap();
    let canonical_root = handle.canonical_root().await.unwrap();
    let resolved = handle
        .resolve_service_path("a/b/c/d.txt", &canonical_root)
        .await
        .expect("deeply nested path should resolve");
    assert_eq!(resolved, root.join("a/b/c/d.txt"));
}

#[tokio::test]
async fn resolve_service_path_dot_current_dir() {
    let handle = make_handle();
    let root = handle.root_cwd().unwrap();
    let canonical_root = handle.canonical_root().await.unwrap();
    let resolved = handle
        .resolve_service_path("./src/./main.rs", &canonical_root)
        .await
        .expect("dot segments should be stripped");
    assert_eq!(resolved, root.join("src/main.rs"));
}

#[tokio::test]
async fn confine_to_root_accepts_path_within_alternative_root() {
    let handle = make_confining_handle();
    let alt = tempfile::tempdir().expect("create alt root");
    let alt_root = alt.path().to_path_buf();
    let target = alt_root.join("src/foo.rs");
    let (confined, _canonical) = handle
        .confine_to_root(&target, &alt_root)
        .await
        .expect("path within the alternative root should resolve");
    assert_eq!(confined, target);
    handle
        .confine_to_workspace_root(&target)
        .await
        .expect_err("path outside the workspace root must be rejected");
}

#[tokio::test]
async fn confine_to_root_rejects_dotdot_escape() {
    let handle = make_confining_handle();
    let alt = tempfile::tempdir().expect("create alt root");
    let err = handle
        .confine_to_root(std::path::Path::new("../../etc/passwd"), alt.path())
        .await
        .expect_err("dotdot escape from the alternative root must be rejected");
    assert!(
        format!("{err}").contains("path escapes workspace root"),
        "error should mention escape: {err}"
    );
}

#[tokio::test]
async fn confine_to_root_rejects_absolute_path_outside_root() {
    let handle = make_confining_handle();
    let alt = tempfile::tempdir().expect("create alt root");
    let err = handle
        .confine_to_root(std::path::Path::new("/etc/passwd"), alt.path())
        .await
        .expect_err("absolute path outside the alternative root must be rejected");
    assert!(
        format!("{err}").contains("escapes workspace root"),
        "error should mention escape: {err}"
    );
}

#[tokio::test]
#[cfg(unix)]
async fn confine_to_root_rejects_symlink_escape() {
    let handle = make_confining_handle();
    let alt = tempfile::tempdir().expect("create alt root");
    let outside = tempfile::tempdir().expect("create outside dir");
    std::fs::write(outside.path().join("secret.txt"), "top secret").expect("write secret");
    std::os::unix::fs::symlink(outside.path(), alt.path().join("escape_link"))
        .expect("create symlink");
    let err = handle
        .confine_to_root(&alt.path().join("escape_link/secret.txt"), alt.path())
        .await
        .expect_err("symlink escaping the alternative root must be rejected");
    assert!(
        format!("{err}").contains("symlink escape"),
        "error should mention symlink escape: {err}"
    );
}

/// Off by default: an out-of-root absolute path is passed through, not rejected.
#[tokio::test]
async fn confine_to_workspace_root_unconfined_by_default_allows_escape() {
    let handle = make_handle();
    let outside = tempfile::tempdir().expect("create outside dir");
    let target = outside.path().join("secret.txt");
    let (resolved, walk_root) = handle
        .confine_to_workspace_root(&target)
        .await
        .expect("unconfined resolution must not reject an outside path");
    assert_eq!(resolved, target, "path is passed through unchanged");
    assert!(
        walk_root.is_none(),
        "no confining walk root when confinement is off"
    );
}

/// Off by default: a symlink escaping the root is followed, not rejected.
#[tokio::test]
#[cfg(unix)]
async fn confine_to_workspace_root_unconfined_by_default_follows_symlink() {
    let handle = make_handle();
    let root = handle.root_cwd().unwrap();
    let outside = tempfile::tempdir().expect("create outside dir");
    std::fs::write(outside.path().join("secret.txt"), "ok").expect("write secret");
    std::os::unix::fs::symlink(outside.path(), root.join("escape_link")).expect("create symlink");
    let link_path = root.join("escape_link/secret.txt");
    let (resolved, walk_root) = handle
        .confine_to_workspace_root(&link_path)
        .await
        .expect("unconfined resolution must follow a symlink out of the root");
    assert_eq!(resolved, link_path);
    assert!(walk_root.is_none());
}

#[tokio::test]
async fn per_session_hunk_tracker_isolation() {
    let handle = make_handle();
    let child = handle
        .fork_session(fork_cfg_with(
            "child",
            CapabilityMode::ReadWrite,
            None,
            Some("main"),
        ))
        .await
        .expect("fork should succeed");
    child.hunk_tracker().record_agent_write(
        std::path::PathBuf::from("/tmp/test-file.rs"),
        "fn main() {}".to_string(),
        0,
        None,
    );
    let child_hunks = child.hunk_tracker().get_all_hunks().await;
    assert!(
        !child_hunks.is_empty(),
        "child session should have tracked hunks"
    );
    let main = handle.session("main").expect("main session present");
    let main_hunks = main.hunk_tracker().get_all_hunks().await;
    assert!(
        main_hunks.is_empty(),
        "main session hunk tracker must be isolated from child: got {} hunks",
        main_hunks.len()
    );
}

#[tokio::test]
async fn cancel_tool_call_marks_call_completed() {
    let handle = make_handle();
    let tracker = handle.activity_tracker();
    tracker.tool_call_started("call-1", "read_file", Some("main"));
    assert_eq!(tracker.snapshot().active_tool_calls, 1);
    handle.cancel_tool_call("main", "call-1");
    assert_eq!(
        tracker.snapshot().active_tool_calls,
        0,
        "cancel_tool_call should mark the call as completed"
    );
}

#[tokio::test]
async fn cancel_tool_call_unknown_id_is_noop() {
    let handle = make_handle();
    handle.cancel_tool_call("main", "never-started");
    assert_eq!(handle.activity_tracker().snapshot().active_tool_calls, 0);
}

#[tokio::test]
async fn on_session_ended_clears_turn_active() {
    let handle = make_handle();
    let tracker = handle.activity_tracker();
    tracker.turn_started("main", 1);
    assert!(tracker.is_turn_active("main"));
    handle.on_session_ended("main");
    assert!(
        !tracker.is_turn_active("main"),
        "on_session_ended should clear turn_active"
    );
}

#[tokio::test]
async fn on_session_ended_unknown_session_is_noop() {
    let handle = make_handle();
    let tracker = handle.activity_tracker();
    let sessions_before = tracker.known_sessions();
    handle.on_session_ended("nonexistent");
    assert_eq!(
        tracker.known_sessions(),
        sessions_before,
        "on_session_ended must not create a new session entry"
    );
}

#[tokio::test]
async fn fork_session_inherits_viewer_ctx_from_parent() {
    let handle = make_handle();
    handle.drop_session("main", "main").expect("drop main");
    let parent = handle
        .create_session_with_tracker_and_viewer_ctx(
            "main",
            handle.root_cwd().unwrap(),
            xai_hunk_tracker::HunkTrackerHandle::noop(),
            None,
            CapabilityMode::All,
            Some(xai_tool_runtime::WorkspaceViewerContext {
                stream_tool_progress: true,
            }),
        )
        .expect("create parent");
    assert!(parent.viewer_ctx().is_some());
    let child = handle
        .fork_session(fork_cfg_with(
            "child",
            CapabilityMode::ReadWrite,
            None,
            Some("main"),
        ))
        .await
        .expect("fork should succeed");
    let inherited = child.viewer_ctx().expect("child inherits viewer_ctx");
    assert!(
        inherited.stream_tool_progress,
        "child must inherit the parent's stream_tool_progress flag"
    );
}

#[tokio::test]
async fn drop_then_rebind_session_replaces_viewer_ctx_value() {
    let handle = make_handle();
    handle.drop_session("main", "main").expect("drop main");
    let s1 = handle
        .create_session_with_tracker_and_viewer_ctx(
            "main",
            handle.root_cwd().unwrap(),
            xai_hunk_tracker::HunkTrackerHandle::noop(),
            None,
            CapabilityMode::All,
            Some(xai_tool_runtime::WorkspaceViewerContext {
                stream_tool_progress: true,
            }),
        )
        .expect("first bind");
    assert_eq!(s1.viewer_ctx().map(|c| c.stream_tool_progress), Some(true));
    handle.drop_session("main", "main").expect("drop");
    let s2 = handle
        .create_session_with_tracker_and_viewer_ctx(
            "main",
            handle.root_cwd().unwrap(),
            xai_hunk_tracker::HunkTrackerHandle::noop(),
            None,
            CapabilityMode::All,
            Some(xai_tool_runtime::WorkspaceViewerContext {
                stream_tool_progress: false,
            }),
        )
        .expect("second bind");
    assert_eq!(
        s2.viewer_ctx().map(|c| c.stream_tool_progress),
        Some(false),
        "rebind must surface the new viewer_ctx value"
    );
}

/// The hand-written decode `match` must not drift from the enum's serde snake_case forms.
#[test]
fn session_relationship_wire_forms_round_trip() {
    for variant in [SessionRelationship::Primary, SessionRelationship::Subagent] {
        let wire = serde_json::to_value(variant).unwrap();
        let wire = wire.as_str().unwrap();
        let decoded = decode_session_relationship(wire);
        assert_eq!(
            serde_json::to_value(decoded).unwrap().as_str(),
            Some(wire),
            "{variant:?} must round-trip through decode_session_relationship"
        );
    }
    assert!(matches!(
        decode_session_relationship("nonsense"),
        SessionRelationship::Primary
    ));
}

/// The workspace decodes the bare snake_case `cancellation_category` string back into the enum; unknown / absent values decode to `None`.
#[test]
fn cancellation_category_decode_round_trips() {
    assert_eq!(
        decode_cancellation_category(Some("hook_denied")),
        Some(CancellationCategory::HookDenied),
    );
    assert_eq!(
        decode_cancellation_category(Some("permission_rejected")),
        Some(CancellationCategory::PermissionRejected),
    );
    assert_eq!(decode_cancellation_category(Some("not_a_category")), None);
    assert_eq!(decode_cancellation_category(None), None);
}

/// The extended after-turn cancellation pair is decoded into the `TurnEnded` line.
#[tokio::test]
async fn after_turn_decodes_cancellation_fields_into_events_jsonl() {
    use xai_tool_protocol::turn_hook::{AfterTurnPayload, BeforeTurnPayload, TurnHookOutcome};
    let (handle, home) = make_handle_with_events();
    let sid = "sess-cancel";
    handle
        .on_before_turn(
            sid,
            &BeforeTurnPayload {
                turn_number: 2,
                model_id: "grok-4".to_owned(),
                yolo_mode: false,
                conversation_message_count: 0,
                session_relationship: "primary".to_owned(),
                schema_version: "1.0".to_owned(),
            },
        )
        .await;
    handle
        .on_after_turn(
            sid,
            &AfterTurnPayload {
                turn_number: 2,
                outcome: TurnHookOutcome::Cancelled,
                duration_ms: 10,
                tool_call_count: 0,
                model_id: "grok-4".to_owned(),
                written_repo_paths: Vec::new(),
                cancellation_category: Some("permission_rejected".to_owned()),
                cancellation_context: Some(serde_json::json!({ "recovery": false })),
            },
        )
        .await;
    let path = home.path().join("sessions").join(sid).join("events.jsonl");
    let text = std::fs::read_to_string(&path).expect("events.jsonl must exist");
    let ended = text
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|e| e.get("type").unwrap_or(&serde_json::Value::Null) == "turn_ended")
        .expect("turn_ended must be present");
    assert_eq!(
        ended.get("outcome").unwrap_or(&serde_json::Value::Null),
        "cancelled"
    );
    assert_eq!(
        ended
            .get("cancellation_category")
            .unwrap_or(&serde_json::Value::Null),
        "permission_rejected"
    );
    assert_eq!(
        ended
            .get("cancellation_context")
            .unwrap_or(&serde_json::Value::Null),
        &serde_json::json!({ "recovery": false })
    );
}
