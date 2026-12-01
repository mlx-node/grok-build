use super::super::support::*;
fn at<T>(xs: &[T], i: usize) -> &T {
    let Some(x) = xs.get(i) else {
        panic!("expected index {i}, len {}", xs.len());
    };
    x
}
use super::super::*;
use super::{AutoCompactTriggerInfo, SuppressReason};
use crate::session::SwitchContextWindow;
use crate::session::acp_session::McpReminderMode;
use crate::terminal::AsyncTerminalRunner;
use crate::terminal::runner::{TerminalError, TerminalRunRequest, TerminalRunResult};
use std::sync::OnceLock;
use std::sync::atomic::Ordering::Relaxed;
use tokio::sync::mpsc;
use xai_grok_paths::AbsPathBuf;
use xai_grok_workspace::file_system::MockFs;
use xai_grok_workspace::permission::PermissionHandle;
#[derive(Debug)]
struct DummyTerminal;
#[async_trait::async_trait]
impl AsyncTerminalRunner for DummyTerminal {
    async fn run(&self, _request: TerminalRunRequest) -> Result<TerminalRunResult, TerminalError> {
        Err(TerminalError::Other("dummy terminal".into()))
    }
}
async fn create_test_actor(
    total_tokens: u64,
    context_window: u64,
    threshold_percent: u8,
    gateway_tx: mpsc::UnboundedSender<xai_acp_lib::AcpClientMessage>,
    persistence_tx: mpsc::UnboundedSender<PersistenceMsg>,
) -> SessionActor {
    let cwd = AbsPathBuf::new(std::path::PathBuf::from("/tmp")).unwrap();
    let fs = Arc::new(MockFs::new(cwd.to_path_buf()));
    let terminal = Arc::new(DummyTerminal {});
    let (hunk_tx, _hunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let hunk_tracker_handle = xai_hunk_tracker::HunkTrackerActor::spawn(
        "test-auto-compact".to_string(),
        cwd.to_path_buf(),
        hunk_tx,
        xai_hunk_tracker::TrackingMode::AgentOnly,
        tokio_util::sync::CancellationToken::new(),
    );
    let tool_context = ToolContext::new(cwd.clone(), None, None, fs, terminal, hunk_tracker_handle);
    let state = TokioMutex::new(State {
        running_task: None,
        finalization_gate: Default::default(),
        message_delivery: Default::default(),
        pending_inputs: VecDeque::new(),
        edit_holds: HashMap::new(),
        pending_notifications: Vec::new(),
        notifications_suppressed: false,
        rewindable: false,
        front_message_committed: false,
        hook_block_hold: Default::default(),
        nudges_used_this_session: 0,
    });
    let (chat_event_tx, _chat_event_rx) = tokio::sync::mpsc::unbounded_channel();
    let (event_tx, _event_rx) =
        tokio::sync::mpsc::unbounded_channel::<crate::session::replay_events::SessionEvent>();
    let chat_state_handle = xai_chat_state::ChatStateActor::spawn(
        vec![],
        xai_grok_sampling_types::SamplingConfig {
            base_url: "http://localhost".to_string(),
            model: "test".to_string(),
            context_window: std::num::NonZeroU64::new(context_window)
                .expect("test context_window must be non-zero"),
            ..Default::default()
        },
        Box::new(xai_chat_state::NullChatPersistence),
        chat_event_tx,
        tokio_util::sync::CancellationToken::new(),
    );
    chat_state_handle.record_token_usage(total_tokens);
    SessionActor {
        vcs_root: None,
        transient_retry_enabled: true,
        transient_retries_prompt_total: std::cell::Cell::new(0),
        transient_episode_start: std::cell::Cell::new(None),
        status_wake: Default::default(),
        unattributed_background_usage: std::sync::atomic::AtomicBool::new(false),
        session_info: SessionInfo {
            id: acp::SessionId::new("test-auto-compact"),
            cwd: cwd.as_str().to_string(),
        },
        auth_method_id: test_auth_method_id("test-auth"),
        model_auth_memo: std::cell::RefCell::new(None),
        attribution_callback: None,
        auth_manager: None,
        is_chat_kind: false,
        state,
        notifications: NotificationSender::for_tests(
            GatewaySender::new(gateway_tx),
            persistence_tx,
        ),
        permissions: PermissionHandle::allow_all(),
        tool_context,
        deny_read_globs: Vec::new(),
        mcp_state: Arc::new(TokioMutex::new(McpState::new(vec![]))),
        mcp_strategy: std::cell::Cell::new(McpInitStrategy::Blocking),
        delivery_tools: std::cell::RefCell::new(Vec::new()),
        attach_non_interactive: std::rc::Rc::new(std::cell::Cell::new(false)),
        chat_state_handle,
        current_prompt_id: std::sync::Arc::new(std::sync::Mutex::new(None)),
        active_work: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        pending_interactions: std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashMap::new(),
        )),
        telemetry_enabled: false,
        supports_backend_search: std::cell::Cell::new(false),
        tool_overrides: std::cell::RefCell::new(None),
        resolved_tool_overrides: std::sync::Arc::new(arc_swap::ArcSwapOption::empty()),
        compactions_remaining: std::cell::Cell::new(None),
        compaction_at_tokens: std::cell::Cell::new(None),
        doom_loop_recovery: None,
        doom_loop_turn_tally: Default::default(),
        file_state_tracker: Arc::new(FileStateTracker::new()),
        rewind_pending_prompt: std::sync::Mutex::new(None),
        startup_hints: StartupHints::default(),
        forked_tool_override: None,
        compaction: test_compaction_config(threshold_percent),
        long_reasoning_reminder: crate::session::long_reasoning_reminder::LongReasoningReminder {
            enabled: false,
            tokens: crate::session::long_reasoning_reminder::DEFAULT_TOKENS,
            delay: crate::session::long_reasoning_reminder::DEFAULT_DELAY,
        },
        long_reasoning_turn_state: Default::default(),
        memory: crate::session::memory_state::SessionMemory {
            configured_mode: None,
            v2_config: Default::default(),
            configured_storage: None,
            process_disabled: false,
            config_opt_out: false,
            v2_legacy_carryover: false,
            prompt_sync_pending: std::sync::atomic::AtomicBool::new(false),
            flush_config: crate::config::MemoryFlushConfig::default(),
            is_flushing: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            capture_worker: std::cell::RefCell::new(None),
            dream_workers: crate::session::memory_state::V2DreamWorkers::default(),
            last_capture_failure: std::cell::RefCell::new(None),
            last_flush_compaction: std::sync::atomic::AtomicU64::new(0),
            storage: std::cell::RefCell::new(None),
            save_on_end: true,
            backend_params: None,
            initial_injection_config: Default::default(),
            context_injected: std::sync::atomic::AtomicBool::new(false),
            flush_count: std::sync::atomic::AtomicU64::new(0),
            last_flush_content: std::cell::RefCell::new(None),
            flush_success_count: std::sync::atomic::AtomicU64::new(0),
            flush_error_count: std::sync::atomic::AtomicU64::new(0),
            search_counter: std::cell::RefCell::new(None),
            injection_count: std::sync::atomic::AtomicU64::new(0),
            compaction_recovery_count: std::sync::atomic::AtomicU64::new(0),
            chunks_added: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            init_reindex_handle: std::cell::RefCell::new(None),
            dream_config: Default::default(),
            dream_count: std::sync::atomic::AtomicU64::new(0),
            dream_success_count: std::sync::atomic::AtomicU64::new(0),
            dream_error_count: std::sync::atomic::AtomicU64::new(0),
            token_totals: Default::default(),
        },
        session_start: std::time::Instant::now(),
        inference_idle_timeout: std::time::Duration::from_secs(300),
        uncharged_401_park_enabled: true,
        max_retries: 3,
        rate_limit_waits: crate::session::acp_session::RateLimitWaitConfig::default(),
        max_turns: None,
        pending_interjections: InterjectionBuffer::new(),
        pending_skill_reminders: Mutex::new(Vec::new()),
        project_agent_dirs: std::sync::OnceLock::new(),
        idle_flush_timeout: None,
        dream_check_timeout: None,
        last_idle_flush_conversation_len: std::sync::atomic::AtomicUsize::new(0),
        event_tx,
        buffering_settings: None,
        client_identifier: None,
        origin_client: None,
        feedback_manager: Arc::new(FeedbackManager::local_only("test-session")),
        upload_queue: Arc::new(OnceLock::new()),
        sync_loop_cancel: None,
        agent: std::cell::RefCell::new(test_agent_default().await),
        last_reported_branch: std::sync::Arc::new(parking_lot::Mutex::new(None)),
        git_head_enabled: false,
        status_line_enabled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        models_manager: Default::default(),
        display_cwd: std::sync::OnceLock::new(),
        active_agent_type: parking_lot::Mutex::new(None),
        queue_exit_reminder_on_approved_exit: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        emit_local_background_tasks: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        active_skill: parking_lot::Mutex::new(None),
        current_prompt_mode: Arc::new(parking_lot::Mutex::new(PromptMode::Agent)),
        turn_start_prompt_mode: parking_lot::Mutex::new(PromptMode::Agent),
        turn_prompt_mode: Arc::new(parking_lot::Mutex::new(PromptMode::Agent)),
        plan_mode: Arc::new(parking_lot::Mutex::new(
            crate::session::plan_mode::PlanModeTracker::new(std::path::PathBuf::from(
                "/tmp/test-session",
            )),
        )),
        goal_enabled: false,
        background_workflows_enabled: false,
        goal_harness_enabled: std::sync::atomic::AtomicBool::new(false),
        goal_harness_availability_reconciled: std::sync::atomic::AtomicBool::new(false),
        goal_tracker: Arc::new(parking_lot::Mutex::new(
            crate::session::goal_tracker::GoalTracker::new(std::path::PathBuf::from(
                "/tmp/test-session",
            )),
        )),
        goal_turn_task_ids: parking_lot::Mutex::new(std::collections::HashSet::new()),
        goal_continuation_streak: std::sync::atomic::AtomicU32::new(0),
        goal_blocked_streak: std::sync::atomic::AtomicU32::new(0),
        goal_update_rx: std::cell::RefCell::new(None),
        goal_update_tx: tokio::sync::mpsc::unbounded_channel().0,
        workflow_manager: crate::session::workflow::manager::WorkflowManager::test_bundle().0,
        workflow_launch_tx: tokio::sync::mpsc::unbounded_channel().0,
        goal_classifier_enabled: false,
        goal_planner_enabled: false,
        goal_summary_enabled: false,
        length_salvage_remote_budget: None,
        goal_verifier_skeptic_count: 1,
        goal_role_models: Default::default(),
        goal_use_current_model_only: false,
        goal_classifier_max_runs: crate::session::goal_classifier::GOAL_CLASSIFIER_MAX_RUNS_DEFAULT,
        goal_strategist_every: 5,
        goal_reverify_after: crate::session::acp_session::GOAL_REVERIFY_AFTER_DEFAULT,
        goal_plan_reconciled: std::sync::atomic::AtomicBool::new(false),
        pending_classifier_completions: parking_lot::Mutex::new(std::collections::VecDeque::new()),
        goal_classifier_in_flight: std::sync::atomic::AtomicBool::new(false),
        managed_mcp_handle: Default::default(),
        initial_client_mcp_servers: Default::default(),
        tool_metadata_snapshot: Arc::new(std::sync::Mutex::new(Default::default())),
        mcp_announcements: Default::default(),
        mcp_reminder_mode: McpReminderMode::Delta,
        mcp_reminder_dirty: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        mcp_connecting_reminder_injected: std::cell::Cell::new(false),
        mcp_refresh_gate: Arc::new(tokio::sync::Mutex::new(())),
        user_input_generation: std::sync::atomic::AtomicU64::new(0),
        laziness_debug_log: None,
        last_live_orphan_reconcile: std::cell::Cell::new(None),
        deferred_prefix: DeferredPrefix::new(),
        mcp_startup_waits: Default::default(),
        mcp_init_tasks: Default::default(),
        weak_self: std::sync::Weak::new(),
        startup_tasks: Default::default(),
        extension_registry: xai_agent_lifecycle::LocalExtensionRegistry::default(),
        last_announced_local_date: std::cell::Cell::new(chrono::Local::now().date_naive()),
        prefix_carries_fallback_date: std::cell::Cell::new(false),
        last_search_prompt_index: std::sync::atomic::AtomicI64::new(-1),
        last_api_request_at: std::sync::atomic::AtomicI64::new(0),
        hook_registry: std::cell::RefCell::new(None),
        hook_disabled: Default::default(),
        turn_report: Default::default(),
        turn_abort: Default::default(),
        turn_end_tx: Default::default(),
        client_hooks: Default::default(),
        hook_resolved_workspace_root: String::new(),
        hook_load_errors: std::cell::RefCell::new(Vec::new()),
        plugin_registry: std::cell::RefCell::new(None),
        plugin_registry_handle: None,
        events: crate::session::events::EventTracker::new(std::path::Path::new("/tmp")),
        observability_bridge: noop_observability_bridge(),
        current_turn_number: std::cell::Cell::new(0),
        turn_phases: std::sync::Arc::default(),
        last_recap_main_turn: std::cell::Cell::new(0),
        recap_in_flight: std::cell::Cell::new(false),
        recap_epoch: std::cell::Cell::new(0),
        turn_summary_task: std::cell::RefCell::new(None),
        turn_summary_generation: std::cell::Cell::new(0),
        title_refresh_task: std::cell::RefCell::new(None),
        title_refresh_generation: std::cell::Cell::new(0),
        next_title_refresh_idx: std::cell::Cell::new(0),
        turn_summary_enabled: false,
        title_refresh_enabled: false,
        session_turn_active: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        streaming_turn_capture: parking_lot::Mutex::new(
            crate::session::acp_session::StreamingTurnCapture::default(),
        ),
        stream_apply_span: parking_lot::Mutex::new(None),
        current_turn_span_id: parking_lot::Mutex::new(None),
        turn_stream_drained: parking_lot::Mutex::new(std::collections::HashMap::new()),
        cancelled_sampling_requests: Default::default(),
        pending_image_strip: parking_lot::Mutex::new(std::collections::HashMap::new()),
        image_strip_rewrite_barrier: ImageStripRewriteBarrier::new(),
        sampler_handle: xai_grok_sampler::SamplerHandle::noop(),
        sampling_gate: None,
        rebuild_spec: crate::session::agent_rebuild::test_rebuild_spec_default(),
        image_description_model: crate::test_support::TEST_MODEL.to_owned(),
        image_describe_cache: Arc::new(crate::session::image_describe::ImageDescribeCache::new()),
        subagent_token_records: parking_lot::Mutex::new(std::collections::HashMap::new()),
        workspace_ops: xai_grok_workspace::WorkspaceOps::for_test(),
        trace_config_template: std::cell::RefCell::new(None),
    }
}
/// Suppression gates both AUTO paths; the reset scope depends on the reason.
/// `other` clears next turn, `credit_block` holds until a successful model call, `size` is sticky until a full reset (success/rewind/model switch).
#[tokio::test(flavor = "current_thread")]
async fn suppression_gates_and_reset_is_reason_scoped() {
    use crate::session::compaction_config::{SUPPRESS_NONE, SUPPRESS_TURN, SUPPRESS_UNTIL_SUCCESS};
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor = create_test_actor(214_000, 200_000, 85, gateway_tx, persistence_tx).await;
            let err = api_error_with_context_window(200_000);
            assert!(actor.check_auto_compact_needed().await.is_some());
            assert!(actor.should_compact_on_error(&err).await);
            actor
                .suppress_auto_compaction(SuppressReason::Other, "", 1_000, 200_000)
                .await;
            assert!(actor.check_auto_compact_needed().await.is_none());
            assert!(!actor.should_compact_on_error(&err).await);
            let _ = actor.compaction.auto_compact_suppressed.compare_exchange(
                SUPPRESS_TURN,
                SUPPRESS_NONE,
                Relaxed,
                Relaxed,
            );
            assert!(actor.check_auto_compact_needed().await.is_some());
            actor
                .suppress_auto_compaction(SuppressReason::CreditBlock, "", 1_000, 200_000)
                .await;
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_UNTIL_SUCCESS
            );
            assert!(actor.check_auto_compact_needed().await.is_none());
            assert!(!actor.should_compact_on_error(&err).await);
            let _ = actor.compaction.auto_compact_suppressed.compare_exchange(
                SUPPRESS_TURN,
                SUPPRESS_NONE,
                Relaxed,
                Relaxed,
            );
            assert!(
                actor.check_auto_compact_needed().await.is_none(),
                "credit-block suppression must survive the per-turn reset"
            );
            let _ = actor.compaction.auto_compact_suppressed.compare_exchange(
                SUPPRESS_UNTIL_SUCCESS,
                SUPPRESS_NONE,
                Relaxed,
                Relaxed,
            );
            assert!(actor.check_auto_compact_needed().await.is_some());
            actor
                .suppress_auto_compaction(SuppressReason::Size, "", 1_000, 200_000)
                .await;
            assert!(actor.check_auto_compact_needed().await.is_none());
            let _ = actor.compaction.auto_compact_suppressed.compare_exchange(
                SUPPRESS_TURN,
                SUPPRESS_NONE,
                Relaxed,
                Relaxed,
            );
            assert!(
                actor.check_auto_compact_needed().await.is_none(),
                "sticky suppression must survive the per-turn reset"
            );
            actor
                .compaction
                .auto_compact_suppressed
                .store(SUPPRESS_NONE, Relaxed);
            assert!(actor.check_auto_compact_needed().await.is_some());
        })
        .await;
}
#[tokio::test(flavor = "current_thread")]
async fn schema_rejection_suppresses_auto_compaction_on_later_turns() {
    use crate::session::compaction_config::{SUPPRESS_NONE, SUPPRESS_STICKY, SUPPRESS_TURN};
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor = create_test_actor(
                    214_000,
                    200_000,
                    85,
                    gateway_tx,
                    persistence_tx,
                )
                .await;
            let schema = r#"{"error":{"message":"the summary request does not match the schema","type":"invalid_request_error"}}"#;
            assert_eq!(
                SessionActor::classify_suppress_reason(schema),
                SuppressReason::Schema
            );
            assert_eq!(
                SessionActor::classify_suppress_reason("mock upstream failure 400"),
                SuppressReason::Other
            );
            actor
                .suppress_auto_compaction(SuppressReason::Schema, "", 1_000, 200_000)
                .await;
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_STICKY
            );
            assert!(actor.check_auto_compact_needed().await.is_none());
            let _ = actor
                .compaction
                .auto_compact_suppressed
                .compare_exchange(SUPPRESS_TURN, SUPPRESS_NONE, Relaxed, Relaxed);
            assert!(
                actor.check_auto_compact_needed().await.is_none(),
                "a schema rejection must keep auto-compaction off after the turn resets"
            );
            actor.compaction.auto_compact_suppressed.store(SUPPRESS_NONE, Relaxed);
            actor
                .suppress_auto_compaction(SuppressReason::Other, "", 1_000, 200_000)
                .await;
            let _ = actor
                .compaction
                .auto_compact_suppressed
                .compare_exchange(SUPPRESS_TURN, SUPPRESS_NONE, Relaxed, Relaxed);
            assert!(
                actor.check_auto_compact_needed().await.is_some(),
                "a plain summary failure must let the next turn compact"
            );
        })
        .await;
}
/// The background two-pass prefire is an AUTO trigger: suppression must gate
/// it (else it silently re-sends the doomed request) and resets re-enable it.
#[tokio::test(flavor = "current_thread")]
async fn suppression_gates_prefire_two_pass() {
    use crate::session::compaction_config::{SUPPRESS_NONE, SUPPRESS_TURN};
    use std::sync::atomic::Ordering::Relaxed;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor = create_test_actor(214_000, 200_000, 85, gateway_tx, persistence_tx).await;
            assert!(actor.should_prefire_two_pass().await);
            actor
                .suppress_auto_compaction(SuppressReason::Size, "", 1_000, 200_000)
                .await;
            assert!(
                !actor.should_prefire_two_pass().await,
                "suppressed prefire must not fire"
            );
            actor
                .compaction
                .auto_compact_suppressed
                .store(SUPPRESS_NONE, Relaxed);
            assert!(actor.should_prefire_two_pass().await);
            actor
                .suppress_auto_compaction(SuppressReason::Other, "", 1_000, 200_000)
                .await;
            assert!(!actor.should_prefire_two_pass().await);
            let _ = actor.compaction.auto_compact_suppressed.compare_exchange(
                SUPPRESS_TURN,
                SUPPRESS_NONE,
                Relaxed,
                Relaxed,
            );
            assert!(actor.should_prefire_two_pass().await);
        })
        .await;
}
/// A model switch clears suppression the switch (or the fresh budget-driven trigger) can resolve — sticky size/schema and a stale per-turn `other` — so the gates re-evaluate against the new window.
/// Account-state credit/auth is covered by `model_switch_keeps_account_state_suppression`.
#[tokio::test(flavor = "current_thread")]
async fn model_switch_clears_sticky_suppression() {
    use crate::session::compaction_config::{PreviousModelInfo, SUPPRESS_NONE};
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor =
                Arc::new(create_test_actor(50_000, 200_000, 85, gateway_tx, persistence_tx).await);
            for reason in [SuppressReason::Size, SuppressReason::Other] {
                actor
                    .suppress_auto_compaction(reason, "", 1_000, 200_000)
                    .await;
                assert_ne!(
                    actor.compaction.auto_compact_suppressed.load(Relaxed),
                    SUPPRESS_NONE,
                    "{reason:?} should set suppression"
                );
                actor.compaction.previous_model.set(Some(PreviousModelInfo {
                    model_slug: "old-small-model".to_string(),
                    context_window: 100_000,
                }));
                actor
                    .maybe_compact_on_model_switch()
                    .await
                    .expect("non-auth model-switch path must not abort");
                assert_eq!(
                    actor.compaction.auto_compact_suppressed.load(Relaxed),
                    SUPPRESS_NONE,
                    "model switch must clear {reason:?} suppression so the gates re-evaluate"
                );
            }
        })
        .await;
}
/// Model switch must not clear credit/auth suppress or compact under it.
#[tokio::test(flavor = "current_thread")]
async fn model_switch_keeps_account_state_suppression() {
    use crate::session::compaction_config::{
        PreviousModelInfo, SUPPRESS_AUTH, SUPPRESS_UNTIL_SUCCESS,
    };
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor =
                Arc::new(create_test_actor(214_000, 200_000, 85, gateway_tx, persistence_tx).await);
            for (reason, expected) in [
                (SuppressReason::CreditBlock, SUPPRESS_UNTIL_SUCCESS),
                (SuppressReason::Auth, SUPPRESS_AUTH),
            ] {
                actor
                    .suppress_auto_compaction(reason, "", 1_000, 200_000)
                    .await;
                assert_eq!(
                    actor.compaction.auto_compact_suppressed.load(Relaxed),
                    expected,
                    "{reason:?} suppress state"
                );
                actor.compaction.previous_model.set(Some(PreviousModelInfo {
                    model_slug: "old-big-model".to_string(),
                    context_window: 400_000,
                }));
                actor
                    .maybe_compact_on_model_switch()
                    .await
                    .expect("suppressed model-switch path must not abort");
                assert_eq!(
                    actor.compaction.auto_compact_suppressed.load(Relaxed),
                    expected,
                    "model switch must NOT clear {reason:?} suppression"
                );
                actor
                    .compaction
                    .auto_compact_suppressed
                    .store(crate::session::compaction_config::SUPPRESS_NONE, Relaxed);
            }
        })
        .await;
}
/// Auth suppress clears on credential recovery, not on a model 200.
#[tokio::test(flavor = "current_thread")]
async fn auth_suppress_clears_on_credential_recovery() {
    use crate::session::compaction_config::{SUPPRESS_AUTH, SUPPRESS_NONE};
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor = create_test_actor(180_000, 200_000, 85, gateway_tx, persistence_tx).await;
            actor
                .suppress_auto_compaction(SuppressReason::Auth, "", 1_000, 200_000)
                .await;
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_AUTH
            );
            assert!(actor.check_auto_compact_needed().await.is_none());
            actor.clear_auth_compact_suppression();
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_NONE
            );
            assert!(actor.check_auto_compact_needed().await.is_some());
        })
        .await;
}
/// Auth recovery must not clear credit suppress.
#[tokio::test(flavor = "current_thread")]
async fn clear_auth_suppress_leaves_credit_suppress() {
    use crate::session::compaction_config::SUPPRESS_UNTIL_SUCCESS;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor = create_test_actor(180_000, 200_000, 85, gateway_tx, persistence_tx).await;
            actor
                .suppress_auto_compaction(SuppressReason::CreditBlock, "", 1_000, 200_000)
                .await;
            actor.clear_auth_compact_suppression();
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_UNTIL_SUCCESS,
                "credential recovery must not clear a credit-block suppress"
            );
        })
        .await;
}
/// After /login, clearing auth suppress must re-enable pre-sampling compact before the next sample.
/// This ordering broke when prepare_sampler ran after the gate.
#[tokio::test(flavor = "current_thread")]
async fn clear_auth_suppress_rearms_pre_sampling_compact_gate() {
    use crate::session::compaction_config::SUPPRESS_AUTH;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor = create_test_actor(180_000, 200_000, 85, gateway_tx, persistence_tx).await;
            actor
                .suppress_auto_compaction(SuppressReason::Auth, "", 1_000, 200_000)
                .await;
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_AUTH
            );
            assert!(
                actor.check_auto_compact_needed().await.is_none(),
                "auth suppress must block pre-sampling compact"
            );
            actor.clear_auth_compact_suppression();
            assert!(
                actor.check_auto_compact_needed().await.is_some(),
                "after credential recovery, pre-sampling compact must re-arm"
            );
        })
        .await;
}
#[test]
fn is_auth_compact_error_classifies_401_messages() {
    let auth =
        acp::Error::internal_error().data("compact failed: API error (status 401 Unauthorized)");
    assert!(SessionActor::is_auth_compact_error(&auth));
    let credit = acp::Error::internal_error().data("compact failed: out of credits");
    assert!(!SessionActor::is_auth_compact_error(&credit));
    let size = acp::Error::internal_error()
        .data("compact failed: The prompt is too long for this model's context window.");
    assert!(!SessionActor::is_auth_compact_error(&size));
}
#[tokio::test(flavor = "current_thread")]
async fn surface_compact_auth_failure_emits_reauthable_retry_state() {
    use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
    use crate::session::storage::SessionUpdate;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, mut persistence_rx) = mpsc::unbounded_channel();
            let actor = create_test_actor(10_000, 200_000, 85, gateway_tx, persistence_tx).await;
            let err = acp::Error::internal_error()
                .data("compact failed: API error (status 401 Unauthorized)");
            let out = actor.surface_compact_auth_failure(err).await;
            assert_eq!(out.code, acp::Error::auth_required().code);
            let mut saw_retry_auth = false;
            while let Ok(msg) = persistence_rx.try_recv() {
                if let PersistenceMsg::Update(SessionUpdate::Xai(notif)) = msg
                    && let XaiSessionUpdate::RetryState(
                        crate::extensions::notification::RetryState::Failed {
                            error_type,
                            message,
                        },
                    ) = &notif.update
                {
                    assert_eq!(error_type, "auth");
                    assert!(
                        message.contains("Unauthorized (401)") || message.contains("401"),
                        "message={message}"
                    );
                    saw_retry_auth = true;
                }
            }
            assert!(
                saw_retry_auth,
                "expected RetryState::Failed auth notification"
            );
        })
        .await;
}
/// The suppression notification text is tailored to the failure reason; the unclassified `Other` bucket carries the normalized real error.
#[test]
fn suppression_notification_message_is_reason_specific() {
    let msg = SessionActor::suppress_notification_message;
    let detail = "compact failed: API error (status 500 Internal Server Error)";
    assert_eq!(
        msg(SuppressReason::CreditBlock, detail),
        "out of credits or over your spending limit. Add credits and retry."
    );
    assert_eq!(
        msg(SuppressReason::Auth, detail),
        "authentication problem — re-authenticate using /login and retry."
    );
    assert_eq!(
        msg(SuppressReason::Size, detail),
        "this conversation is too large to compact."
    );
    assert_eq!(
        msg(SuppressReason::Schema, detail),
        "this conversation can't be summarized."
    );
    assert_eq!(
        msg(SuppressReason::Other, detail),
        "it'll retry on the next turn, or start a new session using /new.\n\
         API error (status 500 Internal Server Error)"
    );
    assert_eq!(
        msg(SuppressReason::Other, ""),
        "it'll retry on the next turn, or start a new session using /new."
    );
    assert_eq!(
        msg(SuppressReason::Other, " \n\t "),
        "it'll retry on the next turn, or start a new session using /new."
    );
    let long_detail = format!("compact failed: {}", "x".repeat(600));
    let truncated = msg(SuppressReason::Other, &long_detail);
    let (headline, detail_line) = truncated.split_once('\n').expect("two-line composition");
    assert_eq!(
        headline,
        "it'll retry on the next turn, or start a new session using /new."
    );
    assert!(
        detail_line.starts_with('x'),
        "detail line starts with the capped detail (no indent): {detail_line}"
    );
    assert!(
        !detail_line.contains(&"x".repeat(400)),
        "detail must be truncated: {} chars",
        detail_line.len()
    );
    assert!(
        detail_line.ends_with('…'),
        "truncation marker: {detail_line}"
    );
}
/// The suppress transition emits one `AutoCompactFailed` carrying exactly the composed, scrubbed message.
#[tokio::test(flavor = "current_thread")]
async fn suppression_emits_composed_notification() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, mut persistence_rx) = mpsc::unbounded_channel();
            let actor = create_test_actor(10_000, 200_000, 85, gateway_tx, persistence_tx).await;
            let Some(&(service, replacement)) =
                crate::sampling::error::SERVICE_NAME_REWRITES.first()
            else {
                panic!("SERVICE_NAME_REWRITES must be non-empty");
            };
            let detail = format!("compact failed: {service}: upstream timeout");
            actor
                .suppress_auto_compaction(SuppressReason::Other, &detail, 1_000, 200_000)
                .await;
            let mut text = None;
            while let Ok(msg) = persistence_rx.try_recv() {
                if let PersistenceMsg::Update(crate::session::storage::SessionUpdate::Xai(notif)) =
                    msg
                    && let crate::extensions::notification::SessionUpdate::AutoCompactFailed {
                        error,
                    } = &notif.update
                {
                    text = Some(error.clone());
                }
            }
            let text = text.expect("expected an AutoCompactFailed notification");
            assert_eq!(
                text,
                SessionActor::suppress_notification_message(SuppressReason::Other, &detail)
            );
            assert!(
                !text.contains(service),
                "service names must never reach the notification: {text}"
            );
            assert!(
                text.contains(&format!("{replacement}: upstream timeout")),
                "scrubbed detail must survive: {text}"
            );
        })
        .await;
}
async fn spawn_deterministic_400_server() -> String {
    spawn_status_body_server(
        400,
        r#"{"error":{"type":"invalid_request_error","message":"bad schema"}}"#,
    )
    .await
}
async fn spawn_deterministic_401_server() -> String {
    spawn_status_body_server(
        401,
        r#"{"error":{"type":"authentication_error","message":"Unauthorized (401)"}}"#,
    )
    .await
}
async fn spawn_transient_500_server() -> String {
    spawn_status_body_server(
        500,
        r#"{"error":{"type":"internal_error","message":"upstream exploded"}}"#,
    )
    .await
}
async fn spawn_status_body_server(status: u16, body: &'static str) -> String {
    spawn_capturing_status_body_server(status, body).await.0
}
/// Like [`spawn_status_body_server`] but also captures each request body (in
/// arrival order), for tests that assert how many attempts a flow made and
/// what each attempt sent.
async fn spawn_capturing_status_body_server(
    status: u16,
    body: &'static str,
) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let status_line = match status {
        400 => "400 Bad Request",
        401 => "401 Unauthorized",
        413 => "413 Payload Too Large",
        500 => "500 Internal Server Error",
        other => panic!("add status line for {other}"),
    };
    let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&captured);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let sink = Arc::clone(&sink);
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut raw = Vec::new();
                let mut buf = [0u8; 8192];
                let request_body = loop {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break String::new(),
                        Ok(n) => {
                            let Some(chunk) = buf.get(..n) else {
                                break String::new();
                            };
                            raw.extend_from_slice(chunk);
                        }
                    }
                    if let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let Some(header_bytes) = raw.get(..header_end) else {
                            break String::new();
                        };
                        let headers = String::from_utf8_lossy(header_bytes).to_ascii_lowercase();
                        let content_length: usize = headers
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        let body_start = header_end + 4;
                        if let Some(body) = raw.get(body_start..body_start + content_length) {
                            break String::from_utf8_lossy(body).into_owned();
                        }
                    }
                };
                sink.lock().unwrap().push(request_body);
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}"), captured)
}
fn switch_target_config(model: &str, base_url: String) -> xai_grok_sampler::SamplerConfig {
    xai_grok_sampler::SamplerConfig {
        api_key: Some("test-key".to_string()),
        base_url,
        model: model.to_string(),
        context_window: 256_000,
        api_backend: crate::sampling::ApiBackend::Responses,
        ..Default::default()
    }
}
/// A family switch compacts with the new model over the lossy view: the request must contain nothing but plain `{role, content}` text messages.
#[tokio::test(flavor = "current_thread")]
async fn family_switch_compacts_lossy_with_new_model() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor =
                Arc::new(create_test_actor(10_000, 200_000, 85, gateway_tx, persistence_tx).await);
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system("sys"),
                ConversationItem::user("hello"),
                ConversationItem::Reasoning(xai_grok_sampling_types::rs::ReasoningItem {
                    id: "tco_res-uuid_call-uuid-0".to_string(),
                    summary: vec![],
                    content: None,
                    encrypted_content: Some("tco_SEALEDCIPHERTEXT".to_string()),
                    status: None,
                }),
                ConversationItem::assistant_tool_calls(vec![xai_grok_sampling_types::ToolCall {
                    id: std::sync::Arc::<str>::from("call_xai_minted_id"),
                    name: "run_terminal_command".to_string(),
                    arguments: std::sync::Arc::<str>::from(r#"{"command":"ls"}"#),
                }]),
                ConversationItem::ToolResult(xai_grok_sampling_types::ToolResultItem {
                    tool_call_id: "call_xai_minted_id".to_string(),
                    content: std::sync::Arc::<str>::from("file listing"),
                    images: Vec::new(),
                }),
                ConversationItem::assistant("done"),
            ]);
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock inference server");
            actor
                .handle_set_session_model(crate::session::SessionModelSwitch {
                    sampling_config: switch_target_config("new-model", server.url()),
                    use_concise: false,
                    is_family_switch: true,
                    apply_prompt_override: false,
                    skip_prompt_rewrite: true,
                    auto_compact_threshold_percent: 85,
                    system_prompt_label: xai_grok_agent::DEFAULT_SYSTEM_PROMPT_LABEL.to_owned(),
                    context_window_selection: SwitchContextWindow::Set(None),
                    supported_context_windows: Vec::new(),
                })
                .await
                .expect("compact failure is log-only; the switch must succeed");
            let requests = server.requests();
            assert!(
                !requests.is_empty(),
                "family switch must fire a compaction sample"
            );
            let body = at(&requests, 0).body.as_ref().unwrap();
            assert_eq!(
                j(body, "model"),
                "new-model",
                "summarizer must be the NEW model"
            );
            for message in j(body, "input").as_array().unwrap() {
                let keys: Vec<&String> = message.as_object().unwrap().keys().collect();
                assert!(
                    keys.iter()
                        .all(|k| *k == "type" || *k == "role" || *k == "content"),
                    "lossy view must send plain text messages, got keys {keys:?} in {message}"
                );
                assert_eq!(j(message, "type"), "message", "non-message item: {message}");
                assert!(
                    j(message, "content").is_string(),
                    "non-text content in {message}"
                );
            }
        })
        .await;
}
/// 401 auto-compact: SUPPRESS_AUTH and a reauthable RetryState (abort for /login).
#[tokio::test(flavor = "current_thread")]
async fn e2e_auto_compact_401_suppresses_auth_and_surfaces_reauth() {
    use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
    use crate::session::compaction_config::SUPPRESS_AUTH;
    use crate::session::storage::SessionUpdate;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, mut persistence_rx) = mpsc::unbounded_channel();
            let actor =
                Arc::new(create_test_actor(180_000, 200_000, 85, gateway_tx, persistence_tx).await);
            let base_url = spawn_deterministic_401_server().await;
            let mut cfg = actor.chat_state_handle.get_sampling_config().await.unwrap();
            cfg.base_url = base_url;
            actor.chat_state_handle.update_sampling_config(cfg);
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system("sys"),
                ConversationItem::user("hello"),
                ConversationItem::assistant("hi"),
                ConversationItem::user("compact me"),
            ]);
            let err = actor
                .run_compact_only(
                    AutoCompactTriggerInfo {
                        tokens_used: 180_000,
                        context_window: 200_000,
                        percentage: 90,
                        reason_override: None,
                    },
                    false,
                )
                .await
                .expect_err("401 mock must fail auto-compact");
            assert!(
                SessionActor::is_auth_compact_error(&err),
                "401 compact failure must classify as auth: {err:?}"
            );
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_AUTH,
                "auth compact failure must use SUPPRESS_AUTH (cleared on re-login)"
            );
            let surfaced = actor.surface_compact_auth_failure(err).await;
            assert_eq!(surfaced.code, acp::Error::auth_required().code);
            let mut saw_retry_auth = false;
            let mut saw_auto_failed = false;
            while let Ok(msg) = persistence_rx.try_recv() {
                if let PersistenceMsg::Update(SessionUpdate::Xai(notif)) = msg {
                    match &notif.update {
                        XaiSessionUpdate::RetryState(
                            crate::extensions::notification::RetryState::Failed {
                                error_type,
                                message,
                            },
                        ) => {
                            assert_eq!(error_type, "auth");
                            assert!(
                                message.contains("Unauthorized") || message.contains("401"),
                                "message={message}"
                            );
                            saw_retry_auth = true;
                        }
                        XaiSessionUpdate::AutoCompactFailed { error } => {
                            assert!(
                                error.contains("/login") || error.contains("authentication"),
                                "auto-failed={error}"
                            );
                            saw_auto_failed = true;
                        }
                        _ => {}
                    }
                }
            }
            assert!(saw_auto_failed, "expected AutoCompactFailed notification");
            assert!(
                saw_retry_auth,
                "expected RetryState::Failed auth so pager can stash + reauth"
            );
            actor.clear_auth_compact_suppression();
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                crate::session::compaction_config::SUPPRESS_NONE
            );
        })
        .await;
}
/// A 413 with a GENERIC body must walk the whole input ladder — verbatim →
/// verbatim_fitted → lossy, one request per stage — and only then suppress
/// as sticky `size`, with the "too large to compact" notification.
#[tokio::test(flavor = "current_thread")]
async fn e2e_auto_compact_413_steps_ladder_then_sticky_size_suppress() {
    use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
    use crate::session::compaction_config::SUPPRESS_STICKY;
    use crate::session::storage::SessionUpdate;
    use std::sync::atomic::Ordering::Relaxed;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, mut persistence_rx) = mpsc::unbounded_channel();
            let actor =
                Arc::new(create_test_actor(180_000, 200_000, 85, gateway_tx, persistence_tx).await);
            let (base_url, requests) = spawn_capturing_status_body_server(
                413,
                r#"{"error":{"type":"request_error","message":"Request failed."}}"#,
            )
            .await;
            let mut cfg = actor.chat_state_handle.get_sampling_config().await.unwrap();
            cfg.base_url = base_url;
            actor.chat_state_handle.update_sampling_config(cfg);
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system("sys"),
                ConversationItem::user("hello"),
                ConversationItem::assistant_tool_calls(vec![xai_grok_sampling_types::ToolCall {
                    id: std::sync::Arc::<str>::from("call_1"),
                    name: "run_terminal_command".to_string(),
                    arguments: std::sync::Arc::<str>::from(r#"{"command":"ls"}"#),
                }]),
                ConversationItem::ToolResult(xai_grok_sampling_types::ToolResultItem {
                    tool_call_id: "call_1".to_string(),
                    content: std::sync::Arc::<str>::from("file listing"),
                    images: Vec::new(),
                }),
                ConversationItem::assistant("hi"),
                ConversationItem::user("compact me"),
            ]);
            actor.chat_state_handle.record_token_usage(180_000);
            actor
                .run_compact_only(
                    AutoCompactTriggerInfo {
                        tokens_used: 180_000,
                        context_window: 200_000,
                        percentage: 90,
                        reason_override: None,
                    },
                    false,
                )
                .await
                .expect_err("413 mock must fail auto-compact");
            let bodies = requests.lock().unwrap().clone();
            assert_eq!(
                bodies.len(),
                3,
                "413 must step the input ladder exactly once per stage"
            );
            assert!(
                !at(&bodies, 0).is_empty(),
                "server must capture request bodies"
            );
            assert_ne!(
                at(&bodies, 2),
                at(&bodies, 0),
                "lossy stage must send a degraded input, not the verbatim payload"
            );
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_STICKY,
                "ladder exhaustion on 413 must suppress as sticky size, not per-turn other"
            );
            let mut saw_size_notification = false;
            while let Ok(msg) = persistence_rx.try_recv() {
                if let PersistenceMsg::Update(SessionUpdate::Xai(notif)) = msg
                    && let XaiSessionUpdate::AutoCompactFailed { error } = &notif.update
                {
                    assert!(
                        error.contains("too large to compact"),
                        "413 exhaustion must surface the size notification, got: {error}"
                    );
                    saw_size_notification = true;
                }
            }
            assert!(
                saw_size_notification,
                "expected the size AutoCompactFailed notification"
            );
        })
        .await;
}
/// Model-switch compact 401 must surface reauth (same path as pre-sampling).
#[tokio::test(flavor = "current_thread")]
async fn e2e_model_switch_compact_401_surfaces_reauth() {
    use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
    use crate::session::compaction_config::{PreviousModelInfo, SUPPRESS_AUTH};
    use crate::session::storage::SessionUpdate;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, mut persistence_rx) = mpsc::unbounded_channel();
            let actor =
                Arc::new(create_test_actor(214_000, 200_000, 85, gateway_tx, persistence_tx).await);
            let base_url = spawn_deterministic_401_server().await;
            let mut cfg = actor.chat_state_handle.get_sampling_config().await.unwrap();
            cfg.base_url = base_url;
            actor.chat_state_handle.update_sampling_config(cfg);
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system("sys"),
                ConversationItem::user("hello"),
                ConversationItem::assistant("hi"),
                ConversationItem::user("compact me"),
            ]);
            actor.chat_state_handle.record_token_usage(214_000);
            actor.compaction.previous_model.set(Some(PreviousModelInfo {
                model_slug: "old-big-model".to_string(),
                context_window: 400_000,
            }));
            let err = actor
                .maybe_compact_on_model_switch()
                .await
                .expect_err("model-switch 401 compact must abort for reauth");
            assert_eq!(err.code, acp::Error::auth_required().code);
            assert!(
                SessionActor::is_auth_compact_error(&err)
                    || err.message.to_ascii_lowercase().contains("unauthorized")
                    || format!("{err:?}").contains("401"),
                "surfaced error should be reauthable auth: {err:?}"
            );
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_AUTH,
                "auth compact failure must use SUPPRESS_AUTH"
            );
            let mut saw_retry_auth = false;
            while let Ok(msg) = persistence_rx.try_recv() {
                if let PersistenceMsg::Update(SessionUpdate::Xai(notif)) = msg
                    && let XaiSessionUpdate::RetryState(
                        crate::extensions::notification::RetryState::Failed {
                            error_type,
                            message,
                        },
                    ) = &notif.update
                {
                    assert_eq!(error_type, "auth");
                    assert!(
                        message.contains("Unauthorized") || message.contains("401"),
                        "message={message}"
                    );
                    saw_retry_auth = true;
                }
            }
            assert!(
                saw_retry_auth,
                "expected RetryState::Failed auth so pager can stash + reauth"
            );
        })
        .await;
}
/// Non-auth model-switch compact failures stay log-only (turn continues).
#[tokio::test(flavor = "current_thread")]
async fn e2e_model_switch_compact_non_auth_failure_does_not_abort() {
    use crate::session::compaction_config::{PreviousModelInfo, SUPPRESS_NONE};
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor =
                Arc::new(create_test_actor(214_000, 200_000, 85, gateway_tx, persistence_tx).await);
            let base_url = spawn_deterministic_400_server().await;
            let mut cfg = actor.chat_state_handle.get_sampling_config().await.unwrap();
            cfg.base_url = base_url;
            actor.chat_state_handle.update_sampling_config(cfg);
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system("sys"),
                ConversationItem::user("hello"),
            ]);
            actor.chat_state_handle.record_token_usage(214_000);
            actor.compaction.previous_model.set(Some(PreviousModelInfo {
                model_slug: "old-big-model".to_string(),
                context_window: 400_000,
            }));
            actor
                .maybe_compact_on_model_switch()
                .await
                .expect("non-auth model-switch compact failure must not abort the turn");
            assert_ne!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_NONE,
                "schema/other compact failure must suppress after attempt"
            );
        })
        .await;
}
/// After clearing auth suppress, a switch to a smaller window can re-evaluate and compact.
#[tokio::test(flavor = "current_thread")]
async fn clear_auth_suppress_allows_model_switch_compact_reeval() {
    use crate::session::compaction_config::{PreviousModelInfo, SUPPRESS_AUTH, SUPPRESS_NONE};
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor =
                Arc::new(create_test_actor(214_000, 200_000, 85, gateway_tx, persistence_tx).await);
            actor
                .suppress_auto_compaction(SuppressReason::Auth, "", 1_000, 200_000)
                .await;
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_AUTH
            );
            actor.compaction.previous_model.set(Some(PreviousModelInfo {
                model_slug: "old-big-model".to_string(),
                context_window: 400_000,
            }));
            actor
                .maybe_compact_on_model_switch()
                .await
                .expect("suppressed switch must not abort");
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_AUTH
            );
            actor.clear_auth_compact_suppression();
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_NONE
            );
            actor.compaction.previous_model.set(Some(PreviousModelInfo {
                model_slug: "old-big-model".to_string(),
                context_window: 400_000,
            }));
            let base_url = spawn_deterministic_400_server().await;
            let mut cfg = actor.chat_state_handle.get_sampling_config().await.unwrap();
            cfg.base_url = base_url;
            actor.chat_state_handle.update_sampling_config(cfg);
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system("sys"),
                ConversationItem::user("hello"),
            ]);
            actor.chat_state_handle.record_token_usage(214_000);
            actor
                .maybe_compact_on_model_switch()
                .await
                .expect("post-clear switch compact re-eval must not abort on non-auth");
            assert_ne!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_NONE,
                "post-clear switch must re-evaluate and attempt compact"
            );
        })
        .await;
}
/// A deterministic failure suppresses auto-compaction only on the AUTO path, never for a bare manual `/compact`.
#[tokio::test(flavor = "current_thread")]
async fn bare_manual_compact_failure_does_not_suppress_auto() {
    use crate::session::compaction_config::SUPPRESS_NONE;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor =
                Arc::new(create_test_actor(50_000, 200_000, 85, gateway_tx, persistence_tx).await);
            let base_url = spawn_deterministic_400_server().await;
            let mut cfg = actor.chat_state_handle.get_sampling_config().await.unwrap();
            cfg.base_url = base_url;
            actor.chat_state_handle.update_sampling_config(cfg);
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system("sys"),
                ConversationItem::user("hello"),
            ]);
            let result = actor.run_compact().await;
            let err = result.expect_err("mock 400 must fail the compaction");
            assert_eq!(
                crate::session::helpers::session_compact::compact_error_kind(&err),
                Some(crate::session::helpers::session_compact::CompactErrorKind::Failed),
                "manual failures must carry the typed failure kind"
            );
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_NONE,
                "manual /compact (even without args) must never set auto-compact suppression"
            );
            let result = actor
                .run_compact_only(
                    AutoCompactTriggerInfo {
                        tokens_used: 180_000,
                        context_window: 200_000,
                        percentage: 90,
                        reason_override: None,
                    },
                    false,
                )
                .await;
            assert!(result.is_err(), "mock 400 must fail the compaction");
            assert_ne!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_NONE,
                "the same deterministic failure on the AUTO path must suppress"
            );
        })
        .await;
}
/// A transient failure (500, retries exhausted) on the AUTO path notifies with guidance and the normalized error.
/// The test takes ~6s: real retry delays run.
#[tokio::test(flavor = "current_thread")]
async fn transient_auto_compact_failure_notifies_with_real_error() {
    use crate::session::compaction_config::SUPPRESS_NONE;
    use std::sync::atomic::Ordering::Relaxed;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, mut persistence_rx) = mpsc::unbounded_channel();
            let actor =
                Arc::new(create_test_actor(50_000, 200_000, 85, gateway_tx, persistence_tx).await);
            let base_url = spawn_transient_500_server().await;
            let mut cfg = actor.chat_state_handle.get_sampling_config().await.unwrap();
            cfg.base_url = base_url;
            actor.chat_state_handle.update_sampling_config(cfg);
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system("sys"),
                ConversationItem::user("hello"),
            ]);
            let result = actor
                .run_compact_only(
                    AutoCompactTriggerInfo {
                        tokens_used: 180_000,
                        context_window: 200_000,
                        percentage: 90,
                        reason_override: None,
                    },
                    false,
                )
                .await;
            assert!(result.is_err(), "mock 500 must fail the compaction");
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_NONE,
                "a transient failure must not suppress auto-compaction"
            );
            let mut error_text = None;
            while let Ok(msg) = persistence_rx.try_recv() {
                if let PersistenceMsg::Update(crate::session::storage::SessionUpdate::Xai(notif)) =
                    msg
                    && let crate::extensions::notification::SessionUpdate::AutoCompactFailed {
                        error,
                    } = &notif.update
                {
                    error_text = Some(error.clone());
                }
            }
            let error_text = error_text.expect("transient failure must emit AutoCompactFailed");
            let (headline, detail_line) = error_text
                .split_once('\n')
                .expect("guidance + detail composition");
            assert_eq!(
                headline,
                "it'll retry on the next turn, or start a new session using /new."
            );
            assert!(
                detail_line.contains("500"),
                "must surface the upstream status: {detail_line}"
            );
            assert!(
                !detail_line
                    .to_ascii_lowercase()
                    .starts_with("compact failed:"),
                "internal prefix must be stripped: {detail_line}"
            );
        })
        .await;
}
/// Point the actor's sampling at a mock server that answers every request with `summary`.
/// Callers keep the returned server bound: dropping it shuts the server down.
async fn route_compaction_to_mock_server(
    actor: &SessionActor,
    summary: String,
) -> xai_grok_test_support::MockInferenceServer {
    let server = xai_grok_test_support::MockInferenceServer::start()
        .await
        .unwrap();
    server.set_response(summary);
    let mut cfg = actor.chat_state_handle.get_sampling_config().await.unwrap();
    cfg.base_url = server.url();
    actor.chat_state_handle.update_sampling_config(cfg);
    server
}
/// A successful compaction lets failed-server announcements fire again.
/// The failure reminder was dropped with the compacted context (unlike connected servers, which the compaction context carries).
/// So the announced episodes clear and the MCP reminder goes dirty for a re-announcement at the next injection.
#[tokio::test(flavor = "current_thread")]
async fn compaction_rearms_failed_server_announcements() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor =
                Arc::new(create_test_actor(50_000, 200_000, 85, gateway_tx, persistence_tx).await);
            let _server =
                route_compaction_to_mock_server(&actor, "Summary of prior work. ".repeat(30)).await;
            let filler = "x".repeat(8_000);
            actor.chat_state_handle.replace_conversation(vec![
                ConversationItem::system("sys"),
                ConversationItem::user(format!("u0 {filler}")),
                ConversationItem::assistant(format!("a0 {filler}")),
                ConversationItem::user("final query"),
            ]);
            actor
                .mcp_announcements
                .lock()
                .failed
                .insert("dead".to_string(), Default::default());
            actor
                .mcp_reminder_dirty
                .store(false, std::sync::atomic::Ordering::Relaxed);
            let result = actor.run_compact().await;
            assert!(result.is_ok(), "compaction should succeed: {result:?}");
            assert!(
                actor.mcp_announcements.lock().failed.is_empty(),
                "compaction must re-arm failed-server announcements"
            );
            assert!(
                actor
                    .mcp_reminder_dirty
                    .load(std::sync::atomic::Ordering::Relaxed),
                "compaction must mark the MCP reminder dirty"
            );
        })
        .await;
}
/// The re-added last query keeps the image parts and `<image_files>` block of the turn it came from,
/// both in the live conversation and in the persisted compaction checkpoint.
#[tokio::test(flavor = "current_thread")]
async fn compaction_keeps_last_user_turn_images_and_paths() {
    const IMAGE_SENTINEL: &str = "data:image/png;base64,last-turn-image-sentinel";
    const IMAGE_FILES_BLOCK: &str =
        "<image_files>\n1. /tmp/test-session/assets/image-1.png\n</image_files>";
    fn carried_image_item(items: &[ConversationItem]) -> Option<&ConversationItem> {
        items
            .iter()
            .find(|item| {
                matches!(
                item,
                ConversationItem::User(user)
                    if user.synthetic_reason.is_human()
                        && user.content.iter().any(|part| {
                            matches!(part, ContentPart::Image { url } if url.as_ref() == IMAGE_SENTINEL)
                        })
            )
            })
    }
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, mut persistence_rx) = mpsc::unbounded_channel();
            let actor = Arc::new(
                create_test_actor(50_000, 200_000, 85, gateway_tx, persistence_tx).await,
            );
            let _server = route_compaction_to_mock_server(
                    &actor,
                    "Summary of prior work. ".repeat(30),
                )
                .await;
            let filler = "x".repeat(8_000);
            actor
                .chat_state_handle
                .replace_conversation(
                    vec![
                ConversationItem::system("sys"),
                ConversationItem::user(format!("u0 {filler}")),
                ConversationItem::assistant(format!("a0 {filler}")),
                ConversationItem::user_with_parts(vec![
                    ContentPart::Text {
                        text: format!(
                            "{IMAGE_FILES_BLOCK}\n\n<user_query>\nwhat is in this screenshot?\n</user_query>"
                        )
                        .into(),
                    },
                    ContentPart::Image {
                        url: IMAGE_SENTINEL.into(),
                    },
                ]),
            ],
                );
            let result = actor.run_compact().await;
            assert!(result.is_ok(), "compaction should succeed: {result:?}");
            let conversation = actor.chat_state_handle.get_conversation().await;
            let carried = carried_image_item(&conversation)
                .expect("compacted history must keep a human item with the image");
            let text = carried.text_content();
            assert!(text.contains(IMAGE_FILES_BLOCK), "{text}");
            assert!(
                text.contains("<user_query>\nwhat is in this screenshot?\n</user_query>"),
                "{text}"
            );
            let mut checkpoint = None;
            while let Ok(message) = persistence_rx.try_recv() {
                if let PersistenceMsg::CompactionCheckpoint(file) = message {
                    checkpoint = Some(file);
                }
            }
            let checkpoint = checkpoint.expect("compaction must persist a checkpoint");
            let persisted = carried_image_item(&checkpoint.compacted_history)
                .expect("checkpoint must keep the human item with the image");
            assert!(persisted.text_content().contains(IMAGE_FILES_BLOCK));
        })
        .await;
}
/// Paths of earlier attachments come back as one note listing only regular files inside the session
/// assets dir, and a second compaction re-harvests that note instead of losing it.
#[tokio::test(flavor = "current_thread")]
async fn compaction_paths_note_survives_second_compaction_and_filters_missing_files() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor = Arc::new(
                create_test_actor(50_000, 200_000, 85, gateway_tx, persistence_tx).await,
            );
            let assets_dir = crate::session::image_describe::session_assets_dir(
                &crate::session::persistence::ensure_owner_only_session_dir(
                        &actor.session_info,
                    )
                    .unwrap(),
            );
            crate::util::grok_home::create_dir_all_owner_only(&assets_dir).unwrap();
            let existing = assets_dir.join("image-note-flow.png");
            std::fs::write(&existing, b"png").unwrap();
            let existing = existing.to_string_lossy().into_owned();
            let missing = assets_dir
                .join("image-gone.png")
                .to_string_lossy()
                .into_owned();
            let planted = "/etc/hostname";
            let _server = route_compaction_to_mock_server(
                    &actor,
                    "Summary of prior work. ".repeat(30),
                )
                .await;
            let filler = "x".repeat(8_000);
            actor
                .chat_state_handle
                .replace_conversation(
                    vec![
                ConversationItem::system("sys"),
                ConversationItem::user(format!(
                    "<image_files>\n1. {existing}\n2. {planted}\n</image_files>\n\n<user_query>\nu0 {filler}\n</user_query>"
                )),
                ConversationItem::assistant(format!("a0 {filler}")),
                ConversationItem::user(format!(
                    "<image_files>\n1. {missing}\n</image_files>\n\n<user_query>\nu1\n</user_query>"
                )),
                ConversationItem::assistant("a1"),
                ConversationItem::user("final query"),
            ],
                );
            let result = actor.run_compact().await;
            assert!(result.is_ok(), "first compaction should succeed: {result:?}");
            let mut conversation = actor.chat_state_handle.get_conversation().await;
            conversation
                .push(ConversationItem::user("<user_query>\nnext task\n</user_query>"));
            conversation.push(ConversationItem::assistant("on it"));
            actor.chat_state_handle.replace_conversation(conversation);
            let result = actor.run_compact().await;
            assert!(result.is_ok(), "second compaction should succeed: {result:?}");
            let conversation = actor.chat_state_handle.get_conversation().await;
            std::fs::remove_file(&existing).unwrap();
            let notes: Vec<String> = conversation
                .iter()
                .filter(|item| {
                    matches!(
                        item,
                        ConversationItem::User(user)
                            if user.synthetic_reason == SyntheticReason::CompactionMeta
                    )
                })
                .map(ConversationItem::text_content)
                .filter(|text| text.starts_with("<image_files>"))
                .collect();
            let [note] = notes.as_slice() else {
                panic!("exactly one paths note expected, got: {notes:?}");
            };
            assert_eq!(note.matches(existing.as_str()).count(), 1, "{note}");
            assert!(!note.contains(missing.as_str()), "{note}");
            assert!(!note.contains(planted), "{note}");
        })
        .await;
}
/// A forked session whose whole-transcript inherited prefix alone exceeds the auto-compact threshold releases the prefix on compaction.
/// That lets the conversation actually shrink below the threshold.
/// The release stays sticky across further compactions (no unbounded compaction loop).
#[tokio::test(flavor = "current_thread")]
async fn forked_prefix_released_under_pressure_and_stays_released() {
    use crate::session::compaction_config::SUPPRESS_NONE;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let filler = "x".repeat(8_000);
            let mut conv = vec![ConversationItem::system("small system prompt")];
            for i in 0..9 {
                conv.push(ConversationItem::user(format!("u{i} {filler}")));
                conv.push(ConversationItem::assistant(format!("a{i} {filler}")));
            }
            conv.push(ConversationItem::user("final query"));
            let prefix_len = conv.len();
            let mut actor = create_test_actor(0, 40_000, 80, gateway_tx, persistence_tx).await;
            actor.startup_hints.inherited_prefix_len = Some(prefix_len);
            let actor = Arc::new(actor);
            let _server =
                route_compaction_to_mock_server(&actor, "Summary of prior work. ".repeat(30)).await;
            actor.chat_state_handle.replace_conversation(conv);
            let threshold_tokens = 40_000u64 * 80 / 100;
            let before = actor.chat_state_handle.get_total_tokens().await;
            assert!(
                before > threshold_tokens,
                "seed must exceed threshold: {before} <= {threshold_tokens}"
            );
            let result = actor.run_compact().await;
            assert!(result.is_ok(), "compaction should succeed: {result:?}");
            assert!(
                actor.compaction.prefix_released.load(Relaxed),
                "prefix must be released under pressure"
            );
            let after = actor.chat_state_handle.get_total_tokens().await;
            assert!(
                after < threshold_tokens,
                "released history must drop below threshold: {after} >= {threshold_tokens}"
            );
            assert!(
                actor.chat_state_handle.get_conversation_len().await < prefix_len,
                "conversation must shrink below the pinned prefix floor"
            );
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_NONE,
                "a shrunk conversation must not suppress AUTO"
            );
            let result = actor.run_compact().await;
            assert!(
                result.is_ok(),
                "second compaction should succeed: {result:?}"
            );
            assert!(
                actor.compaction.prefix_released.load(Relaxed),
                "release must stay sticky across compactions"
            );
            let after2 = actor.chat_state_handle.get_total_tokens().await;
            assert!(
                after2 < threshold_tokens,
                "sticky release must keep the session under threshold: {after2}"
            );
        })
        .await;
}
/// The pathological case: even the released (summarized) history exceeds the threshold because the system prompt alone is over budget.
/// A forked session then sets sticky suppression instead of clearing it, WITHOUT a user-facing failure event.
/// So AUTO is not immediately re-enabled while the compaction itself still reports success.
#[tokio::test(flavor = "current_thread")]
async fn forked_release_still_over_threshold_suppresses_auto() {
    use crate::session::compaction_config::SUPPRESS_STICKY;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, mut persistence_rx) = mpsc::unbounded_channel();
            let huge_system = "s".repeat(150_000);
            let conv = vec![
                ConversationItem::system(huge_system),
                ConversationItem::user("q"),
                ConversationItem::assistant("a"),
                ConversationItem::user("final query"),
            ];
            let prefix_len = conv.len();
            let mut actor = create_test_actor(0, 40_000, 80, gateway_tx, persistence_tx).await;
            actor.startup_hints.inherited_prefix_len = Some(prefix_len);
            let actor = Arc::new(actor);
            let _server = route_compaction_to_mock_server(&actor, "Summary. ".repeat(70)).await;
            actor.chat_state_handle.replace_conversation(conv);
            let threshold_tokens = 40_000u64 * 80 / 100;
            let before = actor.chat_state_handle.get_total_tokens().await;
            assert!(
                before > threshold_tokens,
                "seed must exceed threshold: {before}"
            );
            let result = actor.run_compact().await;
            assert!(result.is_ok(), "compaction should succeed: {result:?}");
            assert!(
                actor.compaction.prefix_released.load(Relaxed),
                "prefix must be released under pressure"
            );
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_STICKY,
                "an over-threshold released history must set sticky suppression"
            );
            let mut saw_failure = false;
            while let Ok(msg) = persistence_rx.try_recv() {
                if let PersistenceMsg::Update(crate::session::storage::SessionUpdate::Xai(notif)) =
                    msg
                    && matches!(
                        &notif.update,
                        crate::extensions::notification::SessionUpdate::AutoCompactFailed { .. }
                    )
                {
                    saw_failure = true;
                }
            }
            assert!(
                !saw_failure,
                "successful compaction must not emit AutoCompactFailed"
            );
        })
        .await;
}
/// The cancel error carries the typed kind AND still extracts to the plain cancel text for text-only consumers (old pagers, log sinks).
#[test]
fn cancelled_error_is_typed_and_extracts_to_cancel_text() {
    use crate::session::helpers::session_compact::{COMPACT_CANCELLED_MSG, CompactFailure};
    use crate::session::helpers::session_compact::{CompactErrorKind, compact_error_kind};
    let err = CompactFailure::cancelled_error();
    assert_eq!(compact_error_kind(&err), Some(CompactErrorKind::Cancelled));
    assert_eq!(
        crate::sampling::error::acp_error_message(&err),
        COMPACT_CANCELLED_MSG
    );
    assert_eq!(
        SessionActor::user_facing_compact_error(&crate::sampling::error::acp_error_message(&err)),
        COMPACT_CANCELLED_MSG
    );
}
/// Raw producer input is scrubbed, single-lined, and capped at the chokepoint; already-normalized input passes through byte-identical.
#[test]
fn compact_error_data_scrubs_and_caps_raw_producer_input() {
    use crate::session::helpers::session_compact::{CompactErrorKind, compact_error_data};
    let Some(&(service, replacement)) = crate::sampling::error::SERVICE_NAME_REWRITES.first()
    else {
        panic!("SERVICE_NAME_REWRITES must be non-empty");
    };
    let raw = format!("{service} exploded:\nsecond line {}", "z".repeat(400));
    let data = compact_error_data(CompactErrorKind::Failed, &raw);
    let message = j(&data, "message").as_str().expect("message key");
    assert!(
        !message.contains(service),
        "service names must be scrubbed at the wire: {message}"
    );
    assert!(
        message.starts_with(&format!("{replacement} exploded: second line")),
        "scrubbed and single-lined: {message}"
    );
    assert!(message.len() <= 300, "capped: {} bytes", message.len());
    assert!(message.ends_with('…'), "truncation marker: {message}");
    let cased = service.to_ascii_uppercase();
    assert_eq!(
        j(
            &compact_error_data(CompactErrorKind::Failed, &format!("{cased} timed out")),
            "message",
        ),
        &format!("{replacement} timed out")
    );
    let normalized = "API error (status 400 Bad Request): invalid_image: too big";
    assert_eq!(
        j(
            &compact_error_data(CompactErrorKind::Failed, normalized),
            "message",
        ),
        normalized
    );
}
/// Prefix strip (nested wrappers included), single-line, and cap.
#[test]
fn user_facing_compact_error_strips_prefix_single_lines_and_caps() {
    use crate::session::helpers::session_compact::{COMPACT_CANCELLED_MSG, COMPACT_FAILED_PREFIX};
    assert_eq!(
        SessionActor::user_facing_compact_error("compact failed: API error\n  detail  line\t2"),
        "API error detail line 2"
    );
    let nested = xai_grok_compaction::sampler::CompactionSampleError::Build(format!(
        "{COMPACT_FAILED_PREFIX}API error (status 400 Bad Request): invalid_image: too big"
    ))
    .to_string();
    assert_eq!(
        SessionActor::user_facing_compact_error(&nested),
        "API error (status 400 Bad Request): invalid_image: too big"
    );
    assert_eq!(
        SessionActor::user_facing_compact_error(
            "COMPACT FAILED: Compaction Sampler Start Failed: connection refused"
        ),
        "connection refused",
        "prefixes strip case-insensitively and in any order"
    );
    assert_eq!(
        SessionActor::user_facing_compact_error(&format!(
            "{}conversation is empty",
            super::COMPACTION_FAILED_GUARD_PREFIX
        )),
        "conversation is empty"
    );
    assert_eq!(
        SessionActor::user_facing_compact_error(COMPACT_CANCELLED_MSG),
        COMPACT_CANCELLED_MSG
    );
    for (pattern, replacement) in crate::sampling::error::SERVICE_NAME_REWRITES {
        assert_eq!(
            SessionActor::user_facing_compact_error(&format!(
                "compact failed: {pattern}: connection reset"
            )),
            format!("{replacement}: connection reset")
        );
    }
    assert_eq!(
        SessionActor::user_facing_compact_error("  no prefix here  "),
        "no prefix here"
    );
    let capped = SessionActor::user_facing_compact_error(&"y".repeat(600));
    assert!(capped.len() <= 300, "capped to {} bytes", capped.len());
    assert!(capped.ends_with('…'), "truncation marker: {capped}");
}
/// `classify_suppress_reason` maps each deterministic-failure shape to its fixed [`SuppressReason`].
#[test]
fn classify_suppress_reason_maps_error_text() {
    let classify = SessionActor::classify_suppress_reason;
    assert_eq!(
        classify("caller does not have permission … spending-limit reached"),
        SuppressReason::CreditBlock
    );
    assert_eq!(
        classify("you have run out of credits"),
        SuppressReason::CreditBlock
    );
    assert_eq!(
        classify("API error (status 402 Payment Required): Grok Build usage balance exhausted"),
        SuppressReason::CreditBlock
    );
    assert_eq!(
        classify("Grok Build usage limit reached"),
        SuppressReason::CreditBlock
    );
    assert_eq!(
        classify("This model's maximum prompt length is 500000"),
        SuppressReason::Size
    );
    assert_eq!(
        classify("compact failed: The prompt is too long for this model's context window."),
        SuppressReason::Size
    );
    assert_eq!(
        classify("provider error: context_length_exceeded"),
        SuppressReason::Size
    );
    assert_eq!(
        classify("API error (status 401 Unauthorized)"),
        SuppressReason::Auth
    );
    assert_eq!(
        classify("provider returned invalid_request_error: messages.3"),
        SuppressReason::Schema
    );
    assert_eq!(
        classify("upstream 500 internal error"),
        SuppressReason::Other
    );
}
/// `SuppressReason::as_str` is the stable telemetry wire value: BQ/OTLP and dashboards key off these exact strings.
/// Lock them so a rename can't break monitoring.
#[test]
fn suppress_reason_as_str_is_stable() {
    assert_eq!(SuppressReason::CreditBlock.as_ref(), "credit_block");
    assert_eq!(SuppressReason::Size.as_ref(), "size");
    assert_eq!(SuppressReason::Auth.as_ref(), "auth");
    assert_eq!(SuppressReason::Schema.as_ref(), "schema");
    assert_eq!(SuppressReason::Other.as_ref(), "other");
}
mod preserve_prefix {
    use super::super::preserve_inherited_prefix;
    use super::super::project_preserved_reseed_tokens;
    use super::at;
    use xai_grok_sampling_types::conversation::ConversationItem;
    #[test]
    fn splices_inherited_with_compacted_suffix() {
        let conversation = vec![
            ConversationItem::system("sys"),
            ConversationItem::user("parent q1"),
            ConversationItem::assistant("parent a1"),
            ConversationItem::user("child q1"),
        ];
        let compacted = vec![
            ConversationItem::system("sys"),
            ConversationItem::user("summary"),
        ];
        let items = preserve_inherited_prefix(&conversation, compacted, 3).expect("Ok");
        assert_eq!(items.len(), 4);
        assert!(matches!(at(&items, 0), ConversationItem::System(_)));
    }
    /// Invariant: a head-only prefix lets compaction shrink the conversation; a whole-transcript prefix does not.
    /// That pinned floor is what causes the compaction loop.
    #[test]
    fn head_only_shrinks_full_transcript_does_not() {
        let mut conversation = vec![ConversationItem::system("sys")];
        for i in 0..8 {
            conversation.push(ConversationItem::user(format!("u{i}")));
            conversation.push(ConversationItem::assistant(format!("a{i}")));
        }
        let compacted = vec![
            ConversationItem::system("sys"),
            ConversationItem::assistant("summary"),
        ];
        let fixed = preserve_inherited_prefix(&conversation, compacted.clone(), 1).expect("Ok");
        assert!(fixed.len() < conversation.len(), "head-only shrinks");
        let buggy =
            preserve_inherited_prefix(&conversation, compacted, conversation.len()).expect("Ok");
        assert!(
            buggy.len() >= conversation.len(),
            "full prefix never shrinks"
        );
    }
    /// The reseed projection calibrates the bytes/4 estimate to real tokens (ratio != 1) and caps at the pre-compaction total.
    /// The release decision then reflects what the trigger applies next turn.
    #[test]
    fn project_preserved_reseed_tokens_calibrates_and_caps() {
        assert_eq!(
            project_preserved_reseed_tokens(30_000, 100_000, 50_000),
            60_000
        );
        assert_eq!(
            project_preserved_reseed_tokens(40_000, 70_000, 35_000),
            70_000
        );
        assert_eq!(
            project_preserved_reseed_tokens(20_000, 40_000, 40_000),
            20_000
        );
        assert_eq!(project_preserved_reseed_tokens(10, 5, 0), 5);
    }
    /// Both prefix and re-injected suffix may carry AGENTS.md; the splice must leave exactly one (else the model sees project instructions twice).
    #[test]
    fn does_not_duplicate_agents_md() {
        let conversation = vec![
            ConversationItem::system("sys"),
            ConversationItem::project_instructions("AGENTS.md"),
            ConversationItem::user("work"),
        ];
        let compacted = vec![
            ConversationItem::system("sys"),
            ConversationItem::project_instructions("AGENTS.md"),
            ConversationItem::user("summary"),
        ];
        let items = preserve_inherited_prefix(&conversation, compacted, 2).expect("Ok");
        let pi = items
            .iter()
            .filter(|i| super::super::is_project_instructions(i))
            .count();
        assert_eq!(pi, 1, "exactly one project-instructions item, not two");
    }
    #[test]
    fn keeps_reinjected_agents_md_when_prefix_lacks_it() {
        let conversation = vec![
            ConversationItem::system("sys"),
            ConversationItem::user("work"),
        ];
        let compacted = vec![
            ConversationItem::system("sys"),
            ConversationItem::project_instructions("AGENTS.md"),
            ConversationItem::user("summary"),
        ];
        let items = preserve_inherited_prefix(&conversation, compacted, 1).expect("Ok");
        let pi = items
            .iter()
            .filter(|i| super::super::is_project_instructions(i))
            .count();
        assert_eq!(
            pi, 1,
            "re-injected AGENTS.md preserved when prefix lacks one"
        );
    }
}
fn api_error_with_context_window(context_window: u64) -> xai_grok_sampler::SamplingErrorInfo {
    xai_grok_sampler::SamplingErrorInfo {
        kind: xai_grok_sampler::SamplingErrorKind::Api,
        status_code: Some(400),
        message: "prompt is too long".to_string(),
        is_retryable: false,
        retry_after_secs: None,
        should_retry: None,
        error_code: None,
        model_metadata: Some(crate::sampling::ResponseModelMetadata {
            context_window: Some(context_window),
            max_completion_tokens: None,
            models_etag: None,
        }),
        empty_response_context: None,
        doom_loop_triggers: None,
        doom_loop_aborted_at_chunk: None,
        credential: xai_grok_sampling_types::SentCredential::Unknown,
    }
}
/// Pre-sampling check uses estimated tokens (includes tool-result delta).
#[tokio::test(flavor = "current_thread")]
async fn test_pre_sampling_uses_estimated_tokens() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _) = mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _) = mpsc::unbounded_channel::<PersistenceMsg>();
            let actor = create_test_actor(80_000, 100_000, 85, gateway_tx, persistence_tx).await;
            let result = actor.check_auto_compact_needed().await;
            assert!(result.is_none(), "80% should not trigger at 85% threshold");
            actor.chat_state_handle.record_token_usage(90_000);
            let result = actor.check_auto_compact_needed().await;
            assert!(result.is_some(), "90% should trigger");
            assert_eq!(result.unwrap().percentage, 90);
        })
        .await;
}
/// Model-switch compaction fires when switching to a smaller context window.
#[tokio::test(flavor = "current_thread")]
async fn test_model_switch_compaction_triggers_on_downgrade() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _) = mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _) = mpsc::unbounded_channel::<PersistenceMsg>();
            let actor = create_test_actor(86_000, 100_000, 85, gateway_tx, persistence_tx).await;
            actor.compaction.previous_model.set(Some(
                crate::session::compaction_config::PreviousModelInfo {
                    model_slug: "large-model".to_string(),
                    context_window: 200_000,
                },
            ));
            let prev = actor.compaction.previous_model.take();
            assert!(prev.is_some());
            let prev = prev.unwrap();
            assert_eq!(prev.context_window, 200_000);
            let cfg = actor.chat_state_handle.get_sampling_config().await.unwrap();
            assert!(prev.context_window > cfg.context_window.get());
            let total = actor.chat_state_handle.get_estimated_total_tokens().await;
            let trigger = actor.should_auto_compact(total, cfg.context_window);
            assert!(trigger.is_some(), "86% > 85% threshold, should trigger");
            actor.compaction.previous_model.set(Some(
                crate::session::compaction_config::PreviousModelInfo {
                    model_slug: "small-model".to_string(),
                    context_window: 50_000,
                },
            ));
            let prev = actor.compaction.previous_model.take().unwrap();
            assert!(prev.context_window <= cfg.context_window.get());
        })
        .await;
}
#[tokio::test(flavor = "current_thread")]
async fn get_transcript_path_returns_some_when_file_exists() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) =
                mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel::<PersistenceMsg>();
            let mut actor =
                create_test_actor(50_000, 200_000, 85, gateway_tx, persistence_tx).await;
            actor.compaction.compaction_mode = xai_chat_state::CompactionMode::Transcript;
            // Own session dir: the cleanup below must not delete files of tests sharing the fixture's id.
            actor.session_info.id = acp::SessionId::new(uuid::Uuid::now_v7().to_string());
            let session_dir = crate::session::persistence::session_dir(&actor.session_info);
            std::fs::create_dir_all(&session_dir).unwrap();
            let updates_path = session_dir.join("updates.jsonl");
            std::fs::write(&updates_path, "{}\n").unwrap();
            let result = actor.get_transcript_path();
            assert!(result.is_some(), "file exists → Some");
            assert!(
                result.as_ref().unwrap().ends_with("updates.jsonl"),
                "path should end with updates.jsonl, got: {:?}",
                result,
            );
            let hint = actor.transcript_hint().expect("transcript hint present");
            assert!(hint.contains("read the full transcript"));
            assert!(hint.ends_with("updates.jsonl"));
            actor.compaction.compaction_mode = xai_chat_state::CompactionMode::Summary;
            assert!(actor.transcript_hint().is_none());
            let _ = std::fs::remove_file(&updates_path);
            let _ = std::fs::remove_dir_all(&session_dir);
        })
        .await;
}
/// Unsigned reasoning from the local server, as the Messages main loop replays it.
fn unsigned_reasoning_history(final_query: String) -> Vec<ConversationItem> {
    let reasoning = |text: &str| {
        ConversationItem::Reasoning(xai_grok_sampling_types::synthesized_reasoning_item(text))
    };
    let tool_call = |id: &str| {
        ConversationItem::assistant_tool_calls(vec![xai_grok_sampling_types::ToolCall {
            id: std::sync::Arc::<str>::from(id),
            name: "grep".to_string(),
            arguments: std::sync::Arc::<str>::from(r#"{"pattern":"fn main"}"#),
        }])
    };
    let filler = "x".repeat(2_000);
    vec![
        ConversationItem::system("sys"),
        ConversationItem::user(format!("u0 {filler}")),
        reasoning("look for main first"),
        tool_call("c1"),
        ConversationItem::tool_result("c1", format!("src/main.rs:1 {filler}")),
        reasoning("found it, report"),
        ConversationItem::assistant(format!("a0 {filler}")),
        ConversationItem::user(final_query),
    ]
}
async fn route_messages_compaction_to_mock_server(
    actor: &SessionActor,
) -> xai_grok_test_support::MockInferenceServer {
    let server = route_compaction_to_mock_server(actor, "Summary of prior work. ".repeat(30)).await;
    let mut cfg = actor.chat_state_handle.get_sampling_config().await.unwrap();
    cfg.api_backend = xai_grok_sampling_types::ApiBackend::Messages;
    actor.chat_state_handle.update_sampling_config(cfg);
    server
}
fn first_messages_body(server: &xai_grok_test_support::MockInferenceServer) -> serde_json::Value {
    let requests = server.requests();
    let Some(body) = requests
        .iter()
        .find(|r| r.path == "/v1/messages")
        .and_then(|r| r.body.clone())
    else {
        panic!(
            "expected a /v1/messages request, got {:?}",
            requests.iter().map(|r| &r.path).collect::<Vec<_>>()
        );
    };
    body
}
fn thinking_block_count(body: &serde_json::Value) -> usize {
    j(body, "messages")
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m.get("content").and_then(serde_json::Value::as_array))
        .flatten()
        .filter(|b| b.get("type").and_then(serde_json::Value::as_str) == Some("thinking"))
        .count()
}
/// `run_compact_inner` sends unsigned reasoning on Messages, so the summary request shares the main loop's prefix.
#[tokio::test(flavor = "current_thread")]
async fn messages_compaction_request_keeps_unsigned_reasoning() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor =
                Arc::new(create_test_actor(50_000, 200_000, 85, gateway_tx, persistence_tx).await);
            let server = route_messages_compaction_to_mock_server(&actor).await;
            actor
                .chat_state_handle
                .replace_conversation(unsigned_reasoning_history("final query".to_string()));
            let result = actor.run_compact().await;
            assert!(result.is_ok(), "compaction should succeed: {result:?}");
            assert_eq!(
                thinking_block_count(&first_messages_body(&server)),
                2,
                "the summary request must replay both unsigned reasoning items"
            );
        })
        .await;
}
/// Prefire pass 1 sends unsigned reasoning on Messages, as `run_compact_inner` does.
#[tokio::test(flavor = "current_thread")]
async fn messages_prefire_pass1_keeps_unsigned_reasoning() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor =
                Arc::new(create_test_actor(50_000, 200_000, 85, gateway_tx, persistence_tx).await);
            {
                let mut agent_slot = actor.agent.borrow_mut();
                let agent = &*agent_slot;
                let mut policy = agent.compaction_policy().clone();
                policy.two_pass_enabled = true;
                *agent_slot = xai_grok_agent::Agent::new(
                    agent.definition().clone(),
                    agent.prompt_context().clone(),
                    agent.system_prompt().to_string(),
                    std::sync::Arc::clone(agent.tool_bridge()),
                    agent.reminder_policy().clone(),
                    policy,
                    vec![],
                    false,
                );
            }
            let server = route_messages_compaction_to_mock_server(&actor).await;
            actor
                .chat_state_handle
                .replace_conversation(unsigned_reasoning_history(format!(
                    "final query {}",
                    "y".repeat(2_000)
                )));
            actor.run_prefire_pass1().await;
            assert_eq!(
                thinking_block_count(&first_messages_body(&server)),
                2,
                "the pass-1 request must replay both unsigned reasoning items"
            );
        })
        .await;
}
/// `auto_compact_completed.tokens_after` and the `totalTokens` the next update sends are the new history's reseeded count:
/// its estimate times the last response's real/estimate ratio, capped at the pre-compaction total.
/// Case `app` is the app's shape (real usage ≈ estimate + tool overhead); case `e1` is E1's scripted engine
/// (235,929 reported for a ~2K-token history the summary does not shrink), whose ratio pushes the reseed to the cap.
/// Mutation that turns `app` red: `ChatStateActor::replace_conversation` keeps the old `total_tokens` (no reseed).
#[tokio::test(flavor = "current_thread")]
async fn auto_compact_reports_the_new_history_tokens() {
    use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
    use crate::session::storage::SessionUpdate;
    async fn compact(history: Vec<ConversationItem>, reported_total: u64) -> (u64, u64, u64, u64) {
        let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
        let (persistence_tx, mut persistence_rx) = mpsc::unbounded_channel();
        let actor = Arc::new(create_test_actor(0, 262_144, 90, gateway_tx, persistence_tx).await);
        let _server =
            route_compaction_to_mock_server(&actor, "Summary of prior work. ".repeat(30)).await;
        actor.chat_state_handle.replace_conversation(history);
        actor.chat_state_handle.record_token_usage(reported_total);
        let estimate_before = xai_chat_state::estimate_conversation_tokens(
            &actor.chat_state_handle.get_conversation().await,
        );
        actor
            .run_compact_only(
                AutoCompactTriggerInfo {
                    tokens_used: reported_total,
                    context_window: 262_144,
                    percentage: 90,
                    reason_override: None,
                },
                false,
            )
            .await
            .expect("auto compaction succeeds");
        let mut tokens_after = None;
        while let Ok(msg) = persistence_rx.try_recv() {
            if let PersistenceMsg::Update(SessionUpdate::Xai(notif)) = msg
                && let XaiSessionUpdate::AutoCompactCompleted {
                    tokens_after: after,
                    ..
                } = notif.update
            {
                tokens_after = Some(after);
            }
        }
        let new_estimate = xai_chat_state::estimate_conversation_tokens(
            &actor.chat_state_handle.get_conversation().await,
        );
        let meta_total = actor.chat_state_handle.get_estimated_total_tokens().await;
        (
            tokens_after.expect("auto_compact_completed sent"),
            meta_total,
            estimate_before,
            new_estimate,
        )
    }
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let filler = "x".repeat(16_800);
            let mut app_history = vec![ConversationItem::system("sys")];
            for i in 0..25 {
                app_history.push(ConversationItem::user(format!("u{i} {filler}")));
                app_history.push(ConversationItem::assistant(format!("a{i} {filler}")));
            }
            app_history.push(ConversationItem::user("final query"));
            let (after, meta_total, estimate_before, new_estimate) =
                compact(app_history, 235_929).await;
            let expected =
                (new_estimate as f64 * (235_929.0 / estimate_before as f64)).round() as u64;
            assert_eq!(
                after, expected,
                "tokens_after = new history estimate x last ratio"
            );
            assert!(after < 235_929 / 10, "the meter must drop at once: {after}");
            assert_eq!(
                meta_total, after,
                "the next update's totalTokens is the same count"
            );

            let e1_history = vec![
                ConversationItem::system("s".repeat(8_000)),
                ConversationItem::user("one"),
                ConversationItem::assistant("one"),
                ConversationItem::user("two"),
            ];
            let (after, meta_total, _, _) = compact(e1_history, 235_939).await;
            assert_eq!(after, 235_939, "a ratio this large reseeds to the cap");
            assert_eq!(meta_total, after);
        })
        .await;
}
/// `auto_compact_completed.summary_tokens` is bytes/4 of the summary item the history holds, on both the auto and the manual path.
#[tokio::test(flavor = "current_thread")]
async fn compaction_completed_carries_stored_summary_tokens() {
    use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
    use crate::session::storage::SessionUpdate;
    async fn compact(auto: bool) -> (Option<u64>, u64) {
        let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
        let (persistence_tx, mut persistence_rx) = mpsc::unbounded_channel();
        let actor = Arc::new(create_test_actor(0, 262_144, 90, gateway_tx, persistence_tx).await);
        let _server =
            route_compaction_to_mock_server(&actor, "Summary of prior work. ".repeat(40)).await;
        let filler = "x".repeat(16_800);
        let mut history = vec![ConversationItem::system("sys")];
        for i in 0..10 {
            history.push(ConversationItem::user(format!("u{i} {filler}")));
            history.push(ConversationItem::assistant(format!("a{i} {filler}")));
        }
        history.push(ConversationItem::user("final query"));
        actor.chat_state_handle.replace_conversation(history);
        actor.chat_state_handle.record_token_usage(100_000);
        if auto {
            actor
                .run_compact_only(
                    AutoCompactTriggerInfo {
                        tokens_used: 100_000,
                        context_window: 262_144,
                        percentage: 90,
                        reason_override: None,
                    },
                    false,
                )
                .await
                .expect("auto compaction succeeds");
        } else {
            actor
                .run_compact()
                .await
                .expect("manual compaction succeeds");
        }
        let mut summary_tokens = None;
        while let Ok(msg) = persistence_rx.try_recv() {
            if let PersistenceMsg::Update(SessionUpdate::Xai(notif)) = msg
                && let XaiSessionUpdate::AutoCompactCompleted {
                    summary_tokens: n,
                    summary_preview,
                    ..
                } = notif.update
            {
                assert_eq!(summary_preview, None, "no summary text copy on the wire");
                summary_tokens = Some(n);
            }
        }
        let stored: Vec<u64> = actor
            .chat_state_handle
            .get_conversation()
            .await
            .iter()
            .filter_map(|item| match item {
                ConversationItem::User(u) => Some(u.content.iter().filter_map(|p| match p {
                    xai_grok_sampling_types::ContentPart::Text { text }
                        if text.starts_with("This session is being continued") =>
                    {
                        Some(xai_token_estimation::estimate_tokens(text))
                    }
                    _ => None,
                })),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(stored.len(), 1, "one summary item in the compacted history");
        (
            summary_tokens.expect("auto_compact_completed sent"),
            stored[0],
        )
    }
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            for auto in [true, false] {
                let (sent, stored) = compact(auto).await;
                assert!(stored > 200, "summary item is the mock summary: {stored}");
                assert_eq!(sent, Some(stored), "auto={auto}");
            }
        })
        .await;
}
/// The stored `auto_compact_completed` line carries `_meta.totalTokens == tokens_after`, so a noReplay restart after a compaction
/// (whose `/compact` turn end carries no count) seeds the compacted count, not the turn before it.
#[tokio::test(flavor = "current_thread")]
async fn compaction_completed_line_stamps_the_post_compaction_count() {
    use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
    use crate::session::storage::SessionUpdate;
    async fn compact(auto: bool) -> (u64, String) {
        let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
        let (persistence_tx, mut persistence_rx) = mpsc::unbounded_channel();
        let actor = Arc::new(create_test_actor(0, 262_144, 90, gateway_tx, persistence_tx).await);
        let _server =
            route_compaction_to_mock_server(&actor, "Summary of prior work. ".repeat(40)).await;
        let filler = "x".repeat(16_800);
        let mut history = vec![ConversationItem::system("sys")];
        for i in 0..10 {
            history.push(ConversationItem::user(format!("u{i} {filler}")));
            history.push(ConversationItem::assistant(format!("a{i} {filler}")));
        }
        history.push(ConversationItem::user("final query"));
        actor.chat_state_handle.replace_conversation(history);
        actor.chat_state_handle.record_token_usage(150_000);
        if auto {
            actor
                .run_compact_only(
                    AutoCompactTriggerInfo {
                        tokens_used: 150_000,
                        context_window: 262_144,
                        percentage: 90,
                        reason_override: None,
                    },
                    false,
                )
                .await
                .expect("auto compaction succeeds");
        } else {
            actor
                .run_compact()
                .await
                .expect("manual compaction succeeds");
        }
        let mut stored = None;
        while let Ok(msg) = persistence_rx.try_recv() {
            if let PersistenceMsg::Update(update) = msg
                && let SessionUpdate::Xai(notif) = &update
                && let XaiSessionUpdate::AutoCompactCompleted { tokens_after, .. } = notif.update
            {
                let meta_total = notif
                    .meta
                    .as_ref()
                    .and_then(|m| m.get("totalTokens"))
                    .and_then(|v| v.as_u64());
                assert_eq!(meta_total, Some(tokens_after), "auto={auto}");
                let line = serde_json::to_string(
                    &crate::session::storage::SessionUpdateEnvelope::from_update(&update)
                        .expect("envelope"),
                )
                .expect("line");
                stored = Some((tokens_after, line));
            }
        }
        let (tokens_after, line) = stored.expect("auto_compact_completed stored");
        assert!(
            tokens_after > 0 && tokens_after < 150_000 / 2,
            "the compaction shrank the count: {tokens_after}"
        );
        assert_eq!(
            actor.chat_state_handle.get_estimated_total_tokens().await,
            tokens_after,
            "the stamp is the count the next update carries"
        );
        (tokens_after, line)
    }
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            for auto in [false, true] {
                let (tokens_after, compacted) = compact(auto).await;
                let before = r#"{"timestamp":1,"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"x"}},"_meta":{"totalTokens":150000}}}"#;
                let turn_end = r#"{"timestamp":3,"method":"_x.ai/session/update","params":{"sessionId":"s","update":{"sessionUpdate":"turn_completed","prompt_id":"p-compact","stop_reason":"end_turn"}}}"#;
                let contents = format!("{before}\n{compacted}\n{turn_end}\n");
                assert_eq!(
                    crate::session::storage::prepare_replay_lines(&contents, None).last_tokens,
                    tokens_after,
                    "auto={auto}"
                );
                let dir = tempfile::tempdir().expect("tempdir");
                let path = dir.path().join("updates.jsonl");
                std::fs::write(&path, &contents).expect("write updates");
                assert_eq!(
                    crate::agent::mvp_agent::MvpAgent::extract_initial_tokens_from_updates(&Some(
                        path
                    )),
                    tokens_after,
                    "auto={auto}"
                );
            }
        })
        .await;
}
/// The per-turn context check records the session's resolved threshold in signals; a model switch's new threshold lands on the next check.
#[tokio::test(flavor = "current_thread")]
async fn auto_compact_check_records_resolved_threshold_in_signals() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, _persistence_rx) = mpsc::unbounded_channel();
            let actor =
                Arc::new(create_test_actor(1_000, 200_000, 77, gateway_tx, persistence_tx).await);
            let _ = actor.check_auto_compact_needed().await;
            let signals = actor.signals_handle().snapshot().await.expect("signals");
            assert_eq!(signals.auto_compact_threshold_percent, Some(77));

            actor.compaction.threshold_percent.set(62);
            let _ = actor.check_auto_compact_needed().await;
            let signals = actor.signals_handle().snapshot().await.expect("signals");
            assert_eq!(signals.auto_compact_threshold_percent, Some(62));
        })
        .await;
}

fn large_compaction_test_history() -> Vec<ConversationItem> {
    let filler = "x".repeat(16_800);
    let mut history = vec![ConversationItem::system("sys")];
    for i in 0..10 {
        history.push(ConversationItem::user(format!("u{i} {filler}")));
        history.push(ConversationItem::assistant(format!("a{i} {filler}")));
    }
    history.push(ConversationItem::user("final query"));
    history
}

fn test_persistence_sampling_client() -> crate::sampling::Client {
    crate::sampling::Client::new(xai_grok_sampler::SamplerConfig {
        api_key: Some("test-key".to_owned()),
        base_url: "http://localhost".to_owned(),
        model: "test-model".to_owned(),
        context_window: 262_144,
        ..Default::default()
    })
    .expect("sampling client")
}

/// When `ReplaceChatHistoryAndAck` returns `NotCommitted`, both manual and auto compaction must
/// fail without mutating in-memory `ChatState`, without emitting `AutoCompactCompleted` or
/// `CompactionCheckpoint`, and later `send_update` calls must keep stamping the uncompacted count.
#[tokio::test(flavor = "current_thread")]
async fn failed_history_replace_aborts_compaction_and_preserves_uncompacted_token_count() {
    use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
    use crate::session::compaction_config::SUPPRESS_TURN;
    use crate::session::storage::SessionUpdate;

    async fn run_case(auto: bool) {
        let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
        let (persistence_tx, mut persistence_rx) = mpsc::unbounded_channel();
        let (actor, mut event_rx) = create_test_actor_with_chat_persistence(
            0,
            262_144,
            90,
            gateway_tx,
            persistence_tx.clone(),
            Box::new(
                crate::session::chat_persistence::ChannelChatPersistence::new(persistence_tx),
            ),
        )
        .await;
        let actor = Arc::new(actor);
        let _server =
            route_compaction_to_mock_server(&actor, "Summary of prior work. ".repeat(40)).await;

        let initial_history = large_compaction_test_history();
        let original_len = initial_history.len();
        actor.chat_state_handle.replace_conversation(initial_history);
        actor.chat_state_handle.record_token_usage(150_000);
        assert_eq!(actor.chat_state_handle.get_total_tokens().await, 150_000);
        // Drain setup messages before starting the failing persistence loop.
        while persistence_rx.try_recv().is_ok() {}
        while event_rx.try_recv().is_ok() {}

        let recorded = Arc::new(std::sync::Mutex::new(Vec::<PersistenceMsg>::new()));
        let recorded_bg = Arc::clone(&recorded);
        let drain_task = tokio::task::spawn_local(async move {
            while let Some(msg) = persistence_rx.recv().await {
                match msg {
                    PersistenceMsg::ReplaceChatHistoryAndAck { respond_to, .. } => {
                        let _ = respond_to.send(Err(xai_chat_state::ReplaceHistoryError::NotCommitted(
                            std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "simulated history rewrite failure",
                            ),
                        )));
                    }
                    other => recorded_bg.lock().unwrap().push(other),
                }
            }
        });

        let result = if auto {
            actor
                .run_compact_only(
                    AutoCompactTriggerInfo {
                        tokens_used: 150_000,
                        context_window: 262_144,
                        percentage: 90,
                        reason_override: None,
                    },
                    false,
                )
                .await
        } else {
            actor.run_compact().await
        };
        assert!(
            result.is_err(),
            "compaction must return Err when history replace fails (auto={auto})"
        );
        assert_eq!(
            actor.chat_state_handle.get_total_tokens().await,
            150_000,
            "total_tokens must stay at pre-compaction count (auto={auto})"
        );
        assert_eq!(
            actor.chat_state_handle.get_estimated_total_tokens().await,
            150_000,
            "estimated_total_tokens must stay at pre-compaction count (auto={auto})"
        );
        assert_eq!(
            actor.chat_state_handle.get_conversation_len().await,
            original_len,
            "conversation must remain uncompacted (auto={auto})"
        );

        // A later update must still stamp `_meta.totalTokens == 150_000`.
        actor
            .send_update(
                acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(
                    acp::ContentBlock::Text(acp::TextContent::new("follow-up")),
                )),
                None,
            )
            .await;
        while let Ok(event) = event_rx.try_recv() {
            if let crate::session::replay_events::SessionEvent::Notification(notif) = event {
                actor.emit_buffered(notif).await;
            }
        }

        if auto {
            assert_eq!(
                actor.compaction.auto_compact_suppressed.load(Relaxed),
                SUPPRESS_TURN,
                "auto compaction failure must suppress retries for this turn"
            );
        }

        // Drop actor so persistence_tx closes and drain_task finishes cleanly.
        drop(actor);
        drain_task.await.unwrap();

        let msgs = recorded.lock().unwrap();
        let mut completed_count = 0usize;
        let mut checkpoint_update_count = 0usize;
        let mut checkpoint_file_count = 0usize;
        let mut failed_count = 0usize;
        let mut follow_up_meta_tokens = None;

        for msg in msgs.iter() {
            match msg {
                PersistenceMsg::CompactionCheckpoint(_) => checkpoint_file_count += 1,
                PersistenceMsg::Update(SessionUpdate::Xai(notif)) => match &notif.update {
                    XaiSessionUpdate::AutoCompactCompleted { .. } => completed_count += 1,
                    XaiSessionUpdate::CompactionCheckpoint(_) => checkpoint_update_count += 1,
                    XaiSessionUpdate::AutoCompactFailed { .. } => failed_count += 1,
                    _ => {}
                },
                PersistenceMsg::Update(SessionUpdate::Acp(notif)) => {
                    if let acp::SessionUpdate::AgentMessageChunk(chunk) = &notif.update
                        && let acp::ContentBlock::Text(t) = &chunk.content
                        && t.text == "follow-up"
                    {
                        follow_up_meta_tokens = notif
                            .meta
                            .as_ref()
                            .and_then(|m| m.get("totalTokens"))
                            .and_then(|v| v.as_u64());
                    }
                }
                _ => {}
            }
        }

        assert_eq!(completed_count, 0, "no AutoCompactCompleted (auto={auto})");
        assert_eq!(
            checkpoint_update_count, 0,
            "no CompactionCheckpoint update (auto={auto})"
        );
        assert_eq!(
            checkpoint_file_count, 0,
            "no CompactionCheckpoint file (auto={auto})"
        );
        assert_eq!(
            follow_up_meta_tokens,
            Some(150_000),
            "subsequent send_update must still stamp pre-compaction totalTokens (auto={auto})"
        );
        if auto {
            assert_eq!(
                failed_count, 1,
                "auto compaction must emit AutoCompactFailed exactly once"
            );
        } else {
            assert_eq!(
                failed_count, 0,
                "manual compaction returns error directly without AutoCompactFailed"
            );
        }
    }

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            run_case(false).await;
            run_case(true).await;
        })
        .await;
}

/// When `ReplaceChatHistoryAndAck` returns `Committed` (rename landed on disk, post-commit
/// bookkeeping/sync failed), compaction must succeed so memory and `AutoCompactCompleted`
/// converge to match the committed `chat_history.jsonl`.
#[tokio::test(flavor = "current_thread")]
async fn committed_history_replace_error_converges_memory_and_emits_compacted_count() {
    use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
    use crate::session::storage::SessionUpdate;

    async fn run_case(auto: bool) {
        let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
        let (persistence_tx, mut persistence_rx) = mpsc::unbounded_channel();
        let (actor, _event_rx) = create_test_actor_with_chat_persistence(
            0,
            262_144,
            90,
            gateway_tx,
            persistence_tx.clone(),
            Box::new(
                crate::session::chat_persistence::ChannelChatPersistence::new(persistence_tx),
            ),
        )
        .await;
        let actor = Arc::new(actor);
        let _server =
            route_compaction_to_mock_server(&actor, "Summary of prior work. ".repeat(40)).await;

        actor
            .chat_state_handle
            .replace_conversation(large_compaction_test_history());
        actor.chat_state_handle.record_token_usage(150_000);
        assert_eq!(actor.chat_state_handle.get_total_tokens().await, 150_000);
        while persistence_rx.try_recv().is_ok() {}

        let recorded = Arc::new(std::sync::Mutex::new(Vec::<PersistenceMsg>::new()));
        let recorded_bg = Arc::clone(&recorded);
        let drain_task = tokio::task::spawn_local(async move {
            while let Some(msg) = persistence_rx.recv().await {
                match msg {
                    PersistenceMsg::ReplaceChatHistoryAndAck { respond_to, .. } => {
                        let _ = respond_to.send(Err(
                            xai_chat_state::ReplaceHistoryError::Committed(std::io::Error::other(
                                "summary bookkeeping failed after rename",
                            )),
                        ));
                    }
                    other => recorded_bg.lock().unwrap().push(other),
                }
            }
        });

        let result = if auto {
            actor
                .run_compact_only(
                    AutoCompactTriggerInfo {
                        tokens_used: 150_000,
                        context_window: 262_144,
                        percentage: 90,
                        reason_override: None,
                    },
                    false,
                )
                .await
        } else {
            actor.run_compact().await
        };
        assert!(
            result.is_ok(),
            "Committed post-rename error must converge and succeed (auto={auto}): {result:?}"
        );

        let compacted_tokens = actor.chat_state_handle.get_total_tokens().await;
        assert!(
            compacted_tokens > 0 && compacted_tokens < 150_000 / 2,
            "memory must converge to compacted count (auto={auto}): {compacted_tokens}"
        );
        assert_eq!(
            actor.chat_state_handle.get_estimated_total_tokens().await,
            compacted_tokens,
            "estimated total tokens must match compacted count (auto={auto})"
        );

        drop(actor);
        drain_task.await.unwrap();

        let msgs = recorded.lock().unwrap();
        let completed = msgs.iter().find_map(|msg| {
            if let PersistenceMsg::Update(SessionUpdate::Xai(notif)) = msg
                && let XaiSessionUpdate::AutoCompactCompleted { tokens_after, .. } = notif.update
            {
                let meta_total = notif
                    .meta
                    .as_ref()
                    .and_then(|m| m.get("totalTokens"))
                    .and_then(|v| v.as_u64());
                Some((tokens_after, meta_total))
            } else {
                None
            }
        });
        assert_eq!(
            completed,
            Some((compacted_tokens, Some(compacted_tokens))),
            "AutoCompactCompleted must report and stamp the compacted count (auto={auto})"
        );
    }

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            run_case(false).await;
            run_case(true).await;
        })
        .await;
}

/// Real `SessionPersistence` + `JsonlStorageAdapter` end-to-end test: when `chat_history.jsonl`
/// cannot be atomically replaced on disk (read-only session directory), `chat_history.jsonl` keeps
/// the uncompacted items, `updates.jsonl` records no `AutoCompactCompleted` or
/// `CompactionCheckpoint`, and both `extract_initial_tokens_from_updates` and in-memory state keep
/// the uncompacted count even after a subsequent `send_update`.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn real_disk_readonly_history_replace_failure_leaves_disk_updates_and_memory_uncompacted() {
    use std::os::unix::fs::PermissionsExt;

    if unsafe { libc::geteuid() } == 0 {
        return;
    }

    struct RestorePermissionsGuard {
        path: std::path::PathBuf,
    }
    impl Drop for RestorePermissionsGuard {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o700));
        }
    }

    async fn flush_persistence(tx: &mpsc::UnboundedSender<PersistenceMsg>) {
        let (respond_to, rx) = tokio::sync::oneshot::channel();
        tx.send(PersistenceMsg::FlushAndAck { respond_to })
            .expect("send FlushAndAck");
        rx.await.expect("FlushAndAck reply").expect("FlushAndAck ok");
    }

    async fn run_case(auto: bool) {
        let session_dir = tempfile::TempDir::new().expect("session dir");
        let info = SessionInfo {
            id: acp::SessionId::new(format!("readonly-compact-auto-{auto}")),
            cwd: session_dir.path().to_string_lossy().into_owned(),
        };
        let persistence = crate::session::persistence::new_with_explicit_dir(
            &info,
            session_dir.path().to_path_buf(),
            acp::ModelId::new("test-model"),
            test_persistence_sampling_client(),
            "test-model".to_owned(),
            crate::session::persistence::ExplicitSessionOpen::New {
                identity: None,
                next_trace_turn: None,
            },
            None,
        )
        .await
        .expect("persistence actor");

        let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
        let (mut actor, mut event_rx) = create_test_actor_with_chat_persistence(
            0,
            262_144,
            90,
            gateway_tx,
            persistence.tx.clone(),
            Box::new(
                crate::session::chat_persistence::ChannelChatPersistence::new(
                    persistence.tx.clone(),
                ),
            ),
        )
        .await;
        actor.session_info = info.clone();
        let actor = Arc::new(actor);
        let _server =
            route_compaction_to_mock_server(&actor, "Summary of prior work. ".repeat(40)).await;

        let initial_history = large_compaction_test_history();
        let original_len = initial_history.len();
        actor.chat_state_handle.replace_conversation(initial_history);
        actor.chat_state_handle.record_token_usage(150_000);
        // Barrier on chat-state actor so ReplaceChatHistory has been queued onto persistence.tx.
        assert_eq!(actor.chat_state_handle.get_total_tokens().await, 150_000);
        actor
            .send_update(
                acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(
                    acp::ContentBlock::Text(acp::TextContent::new("before-compact")),
                )),
                None,
            )
            .await;
        while let Ok(event) = event_rx.try_recv() {
            if let crate::session::replay_events::SessionEvent::Notification(notif) = event {
                actor.emit_buffered(notif).await;
            }
        }
        flush_persistence(&persistence.tx).await;

        let chat_path = session_dir.path().join("chat_history.jsonl");
        let updates_path = session_dir.path().join("updates.jsonl");
        let before_chat_bytes = std::fs::read(&chat_path).expect("initial chat_history.jsonl");
        assert!(!before_chat_bytes.is_empty());
        assert_eq!(
            crate::agent::mvp_agent::MvpAgent::extract_initial_tokens_from_updates(&Some(
                updates_path.clone(),
            )),
            150_000
        );

        // Prevent creating sibling temp files inside session_dir so atomic replace fails before rename.
        std::fs::set_permissions(session_dir.path(), std::fs::Permissions::from_mode(0o500))
            .expect("chmod 0500");
        let restore_guard = RestorePermissionsGuard {
            path: session_dir.path().to_path_buf(),
        };

        let result = if auto {
            actor
                .run_compact_only(
                    AutoCompactTriggerInfo {
                        tokens_used: 150_000,
                        context_window: 262_144,
                        percentage: 90,
                        reason_override: None,
                    },
                    false,
                )
                .await
        } else {
            actor.run_compact().await
        };
        assert!(
            result.is_err(),
            "compaction must fail when chat_history.jsonl cannot be rewritten (auto={auto})"
        );

        // Restore write permissions and emit a subsequent update to verify both memory and replay
        // retain the uncompacted count after later updates.
        drop(restore_guard);
        actor
            .send_update(
                acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(
                    acp::ContentBlock::Text(acp::TextContent::new("after-failed-compact")),
                )),
                None,
            )
            .await;
        while let Ok(event) = event_rx.try_recv() {
            if let crate::session::replay_events::SessionEvent::Notification(notif) = event {
                actor.emit_buffered(notif).await;
            }
        }
        flush_persistence(&persistence.tx).await;

        assert_eq!(
            std::fs::read(&chat_path).expect("chat_history.jsonl after failed compact"),
            before_chat_bytes,
            "chat_history.jsonl on disk must retain the uncompacted items (auto={auto})"
        );
        assert_eq!(
            actor.chat_state_handle.get_conversation_len().await,
            original_len,
            "in-memory conversation must retain the uncompacted items (auto={auto})"
        );
        assert_eq!(
            actor.chat_state_handle.get_total_tokens().await,
            150_000,
            "in-memory total_tokens must remain 150_000 (auto={auto})"
        );
        assert_eq!(
            actor.chat_state_handle.get_estimated_total_tokens().await,
            150_000,
            "in-memory estimated_total_tokens must remain 150_000 (auto={auto})"
        );
        assert!(
            !session_dir.path().join("compaction_checkpoints").exists(),
            "no compaction checkpoint file should be created (auto={auto})"
        );

        let updates_raw = std::fs::read_to_string(&updates_path).expect("updates.jsonl");
        assert!(
            !updates_raw.contains("auto_compact_completed"),
            "updates.jsonl must not contain auto_compact_completed (auto={auto})"
        );
        assert!(
            !updates_raw.contains("compaction_checkpoint"),
            "updates.jsonl must not contain compaction_checkpoint (auto={auto})"
        );
        assert_eq!(
            crate::agent::mvp_agent::MvpAgent::extract_initial_tokens_from_updates(&Some(
                updates_path,
            )),
            150_000,
            "extract_initial_tokens_from_updates must still report 150_000 after later updates (auto={auto})"
        );
    }

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            run_case(false).await;
            run_case(true).await;
        })
        .await;
}

/// Regression (Codex Finding 1): if auto-compaction is aborted mid-await while `ChatStateActor`
/// is waiting on `ReplaceChatHistoryAndAck` (e.g. Ctrl+C or Send Now aborting `run_task`),
/// releasing the ack with `Ok(())` must still atomically commit `last_compaction_prompt_index`,
/// `CompactionSegment` (in `Segments` mode), `CompactionCheckpoint` file, and the
/// `CompactionCheckpoint` update in `updates.jsonl` so rewind sees the compaction boundary.
#[tokio::test(flavor = "current_thread")]
async fn cancelled_auto_compaction_mid_history_ack_still_commits_boundary_checkpoint_and_segment() {
    use crate::extensions::notification::SessionUpdate as XaiSessionUpdate;
    use crate::session::storage::{SessionUpdate, SessionUpdateEnvelope};

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (persistence_tx, mut persistence_rx) = mpsc::unbounded_channel();
            let (mut actor, _event_rx) = create_test_actor_with_chat_persistence(
                0,
                262_144,
                90,
                gateway_tx,
                persistence_tx.clone(),
                Box::new(
                    crate::session::chat_persistence::ChannelChatPersistence::new(persistence_tx),
                ),
            )
            .await;
            actor.compaction.compaction_mode =
                xai_chat_state::CompactionMode::Segments(xai_chat_state::CompactionDetail::Balanced);
            let actor = Arc::new(actor);
            let _server = route_compaction_to_mock_server(
                &actor,
                "Summary of prior work before cancel. ".repeat(30),
            )
            .await;

            let initial_history = large_compaction_test_history();
            let original_len = initial_history.len();
            actor.chat_state_handle.replace_conversation(initial_history);
            actor.chat_state_handle.record_token_usage(150_000);
            let expected_prompt_index = 3usize;
            for _ in 0..expected_prompt_index {
                actor.chat_state_handle.increment_prompt_index();
            }
            assert_eq!(
                actor.chat_state_handle.get_prompt_index().await,
                expected_prompt_index
            );
            assert_eq!(
                actor.chat_state_handle.get_last_compaction_prompt_index().await,
                None
            );
            while persistence_rx.try_recv().is_ok() {}

            let (replace_ack_tx, replace_ack_rx) = tokio::sync::oneshot::channel();
            let recorded = Arc::new(std::sync::Mutex::new(Vec::<PersistenceMsg>::new()));
            let recorded_bg = Arc::clone(&recorded);
            let drain_task = tokio::task::spawn_local(async move {
                let mut replace_ack_tx = Some(replace_ack_tx);
                while let Some(msg) = persistence_rx.recv().await {
                    match msg {
                        PersistenceMsg::ReplaceChatHistoryAndAck { respond_to, .. } => {
                            if let Some(tx) = replace_ack_tx.take() {
                                let _ = tx.send(respond_to);
                            } else {
                                let _ = respond_to.send(Ok(()));
                            }
                        }
                        other => recorded_bg.lock().unwrap().push(other),
                    }
                }
            });

            let compact_actor = Arc::clone(&actor);
            let compact_task = tokio::task::spawn_local(async move {
                compact_actor
                    .run_compact_only(
                        AutoCompactTriggerInfo {
                            tokens_used: 150_000,
                            context_window: 262_144,
                            percentage: 90,
                            reason_override: None,
                        },
                        false,
                    )
                    .await
            });

            let replace_respond_to = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                replace_ack_rx,
            )
            .await
            .expect("timed out waiting for ReplaceChatHistoryAndAck")
            .expect("replace ack sender dropped");

            // Simulate Ctrl+C / Send Now aborting run_task mid-await on history persistence.
            compact_task.abort();
            let join_err = compact_task
                .await
                .expect_err("compaction task should be aborted");
            assert!(join_err.is_cancelled());

            // Now disk rename finishes and persistence acks Ok(()).
            replace_respond_to.send(Ok(())).expect("send history ack");

            // ChatStateActor must have atomically committed history, tokens, and boundary.
            let snapshot = actor
                .chat_state_handle
                .snapshot()
                .await
                .expect("chat state actor alive");
            assert!(
                snapshot.conversation.len() < original_len,
                "conversation must reflect committed compaction: {} vs {original_len}",
                snapshot.conversation.len()
            );
            assert!(
                snapshot.total_tokens > 0 && snapshot.total_tokens < 150_000 / 2,
                "total_tokens must be reseeded for compacted history: {}",
                snapshot.total_tokens
            );
            assert_eq!(
                snapshot.last_compaction_prompt_index,
                Some(expected_prompt_index),
                "last_compaction_prompt_index must be recorded atomically with the commit"
            );

            // Drop actor so persistence_tx closes and drain_task flushes all queued messages.
            drop(actor);
            drain_task.await.unwrap();

            let msgs = recorded.lock().unwrap();
            let mut segment_count = 0usize;
            let mut checkpoint_files = Vec::new();
            let mut checkpoint_updates = Vec::new();
            let mut all_updates = Vec::new();

            for msg in msgs.iter() {
                match msg {
                    PersistenceMsg::CompactionSegment(_) => segment_count += 1,
                    PersistenceMsg::CompactionCheckpoint(file) => {
                        checkpoint_files.push(file.clone());
                    }
                    PersistenceMsg::Update(update) => {
                        all_updates.push(update.clone());
                        if let SessionUpdate::Xai(notif) = update
                            && let XaiSessionUpdate::CompactionCheckpoint(info) = &notif.update
                        {
                            assert!(
                                notif
                                    .meta
                                    .as_ref()
                                    .and_then(|m| m.get("eventId"))
                                    .and_then(|v| v.as_str())
                                    .is_some(),
                                "CompactionCheckpoint update must carry _meta.eventId"
                            );
                            assert!(
                                notif
                                    .meta
                                    .as_ref()
                                    .and_then(|m| m.get("agentTimestampMs"))
                                    .and_then(|v| v.as_i64())
                                    .is_some(),
                                "CompactionCheckpoint update must carry _meta.agentTimestampMs"
                            );
                            checkpoint_updates.push((**info).clone());
                        }
                    }
                    _ => {}
                }
            }

            assert_eq!(
                segment_count, 1,
                "Segments mode must enqueue CompactionSegment atomically on commit"
            );
            assert_eq!(
                checkpoint_files.len(),
                1,
                "CompactionCheckpoint file must be enqueued atomically on commit"
            );
            assert_eq!(
                checkpoint_updates.len(),
                1,
                "CompactionCheckpoint update must be enqueued atomically on commit"
            );
            let ckpt_file = at(&checkpoint_files, 0);
            let ckpt_info = at(&checkpoint_updates, 0);
            assert_eq!(ckpt_file.checkpoint_id, ckpt_info.checkpoint_id);
            assert_eq!(ckpt_file.prompt_index_at_compaction, expected_prompt_index);
            assert_eq!(ckpt_info.prompt_index_at_compaction, expected_prompt_index);

            // Verify rewind's checkpoint lookup finds the compaction boundary from updates.jsonl.
            let dir = tempfile::TempDir::new().expect("temp dir");
            let updates_path = dir.path().join("updates.jsonl");
            let mut raw = String::new();
            for update in &all_updates {
                let env = SessionUpdateEnvelope::from_update(update).expect("envelope");
                raw.push_str(&serde_json::to_string(&env).expect("serialize envelope"));
                raw.push('\n');
            }
            std::fs::write(&updates_path, raw).expect("write updates.jsonl");
            let latest =
                crate::session::helpers::replay::find_latest_compaction_checkpoint(&updates_path)
                    .expect("find_latest_compaction_checkpoint")
                    .expect("compaction checkpoint must be discoverable for rewind");
            assert_eq!(latest.checkpoint_id, ckpt_file.checkpoint_id);
            assert_eq!(latest.prompt_index_at_compaction, expected_prompt_index);
        })
        .await;
}

/// Regression (Codex Finding 2): holding an exclusive lock on `summary.json.lock` must NOT stall
/// `ReplaceChatHistoryAndAck`, `run_compact`, `ChatStateActor` queries, or `cancel_running_task`.
/// Once the lock is released, `SessionPersistence` finishes patching `summary.json` and writing
/// `updates.jsonl` cleanly on disk.
#[tokio::test(flavor = "current_thread")]
async fn stalled_summary_lock_does_not_block_compaction_chat_state_or_cancel() {
    use fs2::FileExt;
    use std::time::Duration;

    async fn flush_persistence(tx: &mpsc::UnboundedSender<PersistenceMsg>) {
        let (respond_to, rx) = tokio::sync::oneshot::channel();
        tx.send(PersistenceMsg::FlushAndAck { respond_to })
            .expect("send FlushAndAck");
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .expect("FlushAndAck timed out")
            .expect("FlushAndAck reply")
            .expect("FlushAndAck ok");
    }

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let session_dir = tempfile::TempDir::new().expect("session dir");
            let info = SessionInfo {
                id: acp::SessionId::new("stalled-summary-lock-compact"),
                cwd: session_dir.path().to_string_lossy().into_owned(),
            };
            let persistence = crate::session::persistence::new_with_explicit_dir(
                &info,
                session_dir.path().to_path_buf(),
                acp::ModelId::new("test-model"),
                test_persistence_sampling_client(),
                "test-model".to_owned(),
                crate::session::persistence::ExplicitSessionOpen::New {
                    identity: None,
                    next_trace_turn: None,
                },
                None,
            )
            .await
            .expect("persistence actor");

            let (gateway_tx, _gateway_rx) = mpsc::unbounded_channel();
            let (mut actor, _event_rx) = create_test_actor_with_chat_persistence(
                0,
                262_144,
                90,
                gateway_tx,
                persistence.tx.clone(),
                Box::new(
                    crate::session::chat_persistence::ChannelChatPersistence::new(
                        persistence.tx.clone(),
                    ),
                ),
            )
            .await;
            actor.session_info = info.clone();
            let actor = Arc::new(actor);
            let _server = route_compaction_to_mock_server(
                &actor,
                "Summary while summary.json.lock is held. ".repeat(30),
            )
            .await;

            let initial_history = large_compaction_test_history();
            let original_len = initial_history.len();
            actor.chat_state_handle.replace_conversation(initial_history);
            actor.chat_state_handle.record_token_usage(150_000);
            assert_eq!(actor.chat_state_handle.get_total_tokens().await, 150_000);
            flush_persistence(&persistence.tx).await;

            let summary_path = session_dir.path().join("summary.json");
            let summary_before: crate::session::persistence::Summary =
                serde_json::from_slice(&std::fs::read(&summary_path).expect("summary.json before"))
                    .expect("parse summary before");
            assert_eq!(summary_before.num_chat_messages, original_len);

            // Hold an exclusive flock on summary.json.lock on another file handle so any
            // apply_summary_patch blocks until we release it.
            let lock_path = session_dir.path().join("summary.json.lock");
            let summary_lock_guard = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_path)
                .expect("open summary.json.lock");
            summary_lock_guard
                .lock_exclusive()
                .expect("acquire exclusive summary.json.lock");

            // Compaction must complete promptly without waiting on summary.json.lock.
            tokio::time::timeout(Duration::from_secs(2), actor.run_compact())
                .await
                .expect("run_compact must not block on summary.json.lock")
                .expect("run_compact should succeed");

            // ChatStateActor queries and cancel_running_task must also complete promptly while
            // summary.json.lock is STILL held.
            let compacted_tokens = tokio::time::timeout(
                Duration::from_secs(2),
                actor.chat_state_handle.get_total_tokens(),
            )
            .await
            .expect("get_total_tokens must not block on summary.json.lock");
            assert!(
                compacted_tokens > 0 && compacted_tokens < 150_000 / 2,
                "compacted total_tokens should be reseeded: {compacted_tokens}"
            );
            let compacted_len = tokio::time::timeout(
                Duration::from_secs(2),
                actor.chat_state_handle.get_conversation_len(),
            )
            .await
            .expect("get_conversation_len must not block on summary.json.lock");
            assert!(
                compacted_len < original_len,
                "in-memory conversation should be compacted: {compacted_len} vs {original_len}"
            );

            let _cancel_outcome = tokio::time::timeout(
                Duration::from_secs(2),
                actor.cancel_running_task(crate::session::CancelOptions {
                    trigger: Some(crate::session::CancelTrigger::CtrlC),
                    ..Default::default()
                }),
            )
            .await
            .expect("cancel_running_task must not block on summary.json.lock");

            // Authoritative chat_history.jsonl is already updated on disk, while summary.json is
            // still held back behind summary.json.lock.
            let chat_lines = std::fs::read_to_string(session_dir.path().join("chat_history.jsonl"))
                .expect("chat_history.jsonl")
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count();
            assert_eq!(
                chat_lines, compacted_len,
                "chat_history.jsonl must already reflect compacted history while summary.json.lock is held"
            );
            let summary_while_locked: crate::session::persistence::Summary =
                serde_json::from_slice(&std::fs::read(&summary_path).expect("summary.json locked"))
                    .expect("parse summary while locked");
            assert_eq!(
                summary_while_locked.num_chat_messages, original_len,
                "summary.json patch must still be blocked on summary.json.lock"
            );

            // Release summary.json.lock and verify queued summary patch + updates flush cleanly.
            summary_lock_guard
                .unlock()
                .expect("unlock summary.json.lock");
            drop(summary_lock_guard);
            flush_persistence(&persistence.tx).await;

            let summary_after: crate::session::persistence::Summary =
                serde_json::from_slice(&std::fs::read(&summary_path).expect("summary.json after"))
                    .expect("parse summary after");
            assert_eq!(
                summary_after.num_chat_messages, compacted_len,
                "summary.json must reflect compacted chat_messages after lock release"
            );

            let updates_path = session_dir.path().join("updates.jsonl");
            let updates_raw = std::fs::read_to_string(&updates_path).expect("updates.jsonl");
            assert!(
                updates_raw.contains("compaction_checkpoint"),
                "updates.jsonl must contain compaction_checkpoint after flush"
            );
            assert!(
                updates_raw.contains("auto_compact_completed"),
                "updates.jsonl must contain auto_compact_completed after flush"
            );
            assert!(
                crate::session::helpers::replay::find_latest_compaction_checkpoint(&updates_path)
                    .expect("find_latest_compaction_checkpoint")
                    .is_some(),
                "compaction checkpoint must be readable from updates.jsonl"
            );
        })
        .await;
}
