use super::*;

#[derive(Clone)]
struct RunShellChildTestRunner {
    contexts: std::sync::Arc<parking_lot::Mutex<std::collections::VecDeque<SubagentSpawnContext>>>,
    complete_first: std::sync::Arc<std::sync::atomic::AtomicBool>,
    gateway: GatewaySender,
}

impl RunShellChildTestRunner {
    fn new(
        contexts: impl IntoIterator<Item = SubagentSpawnContext>,
        complete_first: bool,
        gateway: GatewaySender,
    ) -> Self {
        Self {
            contexts: std::sync::Arc::new(parking_lot::Mutex::new(contexts.into_iter().collect())),
            complete_first: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(complete_first)),
            gateway,
        }
    }
}

impl xai_grok_tools::implementations::grok_build::task::coordinator::ChildRunner
    for RunShellChildTestRunner
{
    type Control = ShellChildRuntime;
    type RootControl =
        xai_grok_tools::implementations::grok_build::task::root_control::NoRootControl;
    type CompletionData = ShellCompletionData;
    type RunFuture = xai_grok_tools::implementations::grok_build::task::coordinator::LocalBoxFuture<
        ChildRunOutput<ShellCompletionData>,
    >;
    type ValidateFuture =
        xai_grok_tools::implementations::grok_build::task::coordinator::LocalBoxFuture<
            SubagentValidateTypeOutcome,
        >;
    type DescribeFuture =
        xai_grok_tools::implementations::grok_build::task::coordinator::LocalBoxFuture<
            SubagentDescribeOutcome,
        >;

    fn run(
        &self,
        run: xai_grok_tools::implementations::grok_build::task::coordinator::ChildRunRequest<
            Self::Control,
        >,
    ) -> Self::RunFuture {
        if self
            .complete_first
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            return Box::pin(std::future::ready(ChildRunOutput {
                result: SubagentResult {
                    success: true,
                    output: std::sync::Arc::from("prior output"),
                    subagent_id: run.request.id.clone(),
                    child_session_id: run.request.id,
                    tool_calls: 2,
                    turns: 1,
                    duration_ms: 7,
                    ..Default::default()
                },
                completion_data: ShellCompletionData::default(),
                snapshot_ref: Some("refs/grok/subagents/prior".to_owned()),
            }));
        }
        let ctx = self.contexts.lock().pop_front().expect("run context");
        let gateway = self.gateway.clone();
        let completion_data = ShellCompletionData::from_context(&ctx, run.attempt_id.clone(), None);
        Box::pin(async move { run_shell_child(run, ctx, completion_data, gateway, None).await })
    }

    fn validate_type(
        &self,
        _subagent_type: String,
        _parent_session_id: String,
    ) -> Self::ValidateFuture {
        Box::pin(std::future::ready(SubagentValidateTypeOutcome::Ok))
    }

    fn describe_type(
        &self,
        _subagent_type: String,
        _harness_agent_type: Option<String>,
        _parent_session_id: String,
    ) -> Self::DescribeFuture {
        Box::pin(std::future::ready(SubagentDescribeOutcome::Unavailable))
    }

    fn supports_wake(&self) -> bool {
        true
    }

    fn on_completed(
        &self,
        completion: ChildCompletion<Self::CompletionData>,
        terminal_published: Box<dyn FnOnce() + Send>,
    ) {
        present_child_completion(completion, &self.gateway, false);
        terminal_published();
    }
}

fn prior_wake_meta(id: &str, model_id: &str) -> SubagentMeta {
    SubagentMeta {
        subagent_id: id.to_owned(),
        attempt_id: Some("at1.prior".to_owned()),
        parent_session_id: "setup-parent".to_owned(),
        child_session_id: id.to_owned(),
        subagent_type: "general-purpose".to_owned(),
        description: "prior description".to_owned(),
        prompt: "prior prompt".to_owned(),
        status: "completed".to_owned(),
        started_at: chrono::Utc::now(),
        completed_at: Some(chrono::Utc::now()),
        duration_ms: Some(7),
        tool_calls: Some(2),
        turns: Some(1),
        error: None,
        effective_context_source: Some("new".to_owned()),
        context_normalized: false,
        fork_copy_error: None,
        persona: None,
        resumed_from: None,
        child_cwd: Some("/tmp".to_owned()),
        worktree_path: None,
        snapshot_ref: Some("refs/grok/subagents/prior".to_owned()),
        effective_model_id: Some(model_id.to_owned()),
        total_tokens_used: None,
    }
}

async fn assert_wake_setup_failure_preserves_prior_durable_state(
    build_failure: impl FnOnce(std::path::PathBuf) -> SubagentSetupFailure,
) {
    use crate::session::storage::StorageAdapter;
    use xai_grok_sampling_types::conversation::ConversationItem;
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };

    let mut ctx = ctx_with_toggle(HashMap::new());
    ctx.sampling_config.model = "test".to_owned();
    ctx.model_id = acp::ModelId::new("test");
    ctx.parent_agent_name = Some("general-purpose".to_owned());
    let meta_dir = tempfile::tempdir().expect("meta dir");
    let id = uuid::Uuid::now_v7().to_string();
    let prior_meta = prior_wake_meta(&id, "test");
    assert!(write_subagent_meta(meta_dir.path(), &prior_meta));
    assert!(write_subagent_output(meta_dir.path(), "prior output"));
    ctx.setup_failure = Some(build_failure(meta_dir.path().to_path_buf()));
    ctx.parent_session_id = "setup-parent".into();
    ctx.parent_cwd = std::path::PathBuf::from("/tmp");
    let child_info = SessionInfo {
        id: acp::SessionId::new(id.clone()),
        cwd: "/tmp".to_owned(),
    };
    let storage = crate::session::storage::jsonl::JsonlStorageAdapter::with_root(
        crate::util::grok_home::grok_home(),
    );
    storage
        .init_session(&child_info, acp::ModelId::new("test"))
        .await
        .expect("session");
    storage
        .append_chat_message(&child_info, &ConversationItem::system("prior system"))
        .await
        .expect("system message");
    storage
        .append_chat_message(&child_info, &ConversationItem::assistant("prior work"))
        .await
        .expect("assistant message");
    storage
        .update_current_model(&child_info, &acp::ModelId::new("prior-model"))
        .await
        .expect("prior model");
    ctx.model_id = acp::ModelId::new("rejected-wake-model");
    ctx.sampling_config.model = "rejected-wake-model".to_owned();
    let child_session_dir = crate::session::persistence::session_dir(&child_info);
    let prior_transcript =
        std::fs::read(child_session_dir.join("chat_history.jsonl")).expect("prior transcript");
    let prior_summary_bytes =
        std::fs::read(child_session_dir.join("summary.json")).expect("prior summary");
    let prior_summary: crate::session::persistence::Summary =
        serde_json::from_slice(&prior_summary_bytes).expect("parse prior summary");
    let (parent_cmd_tx, mut parent_cmd_rx) = mpsc::unbounded_channel();
    ctx.parent_cmd_tx = Some(parent_cmd_tx);
    let (gateway, mut gateway_rx) = test_gateway_with_receiver();
    let (command_tx, command_rx) = SubagentCoordinator::<RunShellChildTestRunner>::channel();
    let coordinator = tokio::task::spawn_local(
        SubagentCoordinator::from_channel(
            command_rx,
            RunShellChildTestRunner::new([ctx], true, gateway),
            CoordinatorConfig::default(),
        )
        .run(),
    );
    let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");
    assert!(
        backend
            .spawn(auto_wake_test_request(&id), None)
            .await
            .expect("prior spawn")
            .success
    );
    while parent_cmd_rx.try_recv().is_ok() {}
    while gateway_rx.try_recv().is_ok() {}
    assert_eq!(
        backend
            .send_active_message(
                ActiveAgentMessageRequest::try_new(&id, "continue").expect("wake request")
            )
            .await,
        ActiveAgentMessageOutcome::NotActiveOrFinalizing
    );
    let restored = backend
        .query(&id, false, None)
        .await
        .expect("restored prior snapshot");
    assert!(matches!(
        restored.status,
        SubagentSnapshotStatus::Completed { ref output, .. } if output == "prior output"
    ));
    drop(backend);
    coordinator.await.expect("coordinator");

    let restored_meta: SubagentMeta = serde_json::from_str(
        &std::fs::read_to_string(meta_dir.path().join("meta.json")).expect("meta"),
    )
    .expect("metadata");
    assert_eq!(prior_meta.attempt_id, restored_meta.attempt_id);
    assert_eq!(prior_meta.status, restored_meta.status);
    assert_eq!(prior_meta.completed_at, restored_meta.completed_at);
    assert_eq!(prior_meta.snapshot_ref, restored_meta.snapshot_ref);
    assert_eq!(prior_meta.error, restored_meta.error);
    assert_eq!(
        read_subagent_output(meta_dir.path()).as_deref(),
        Some("prior output")
    );
    assert_eq!(
        std::fs::read(child_session_dir.join("chat_history.jsonl"))
            .expect("transcript after rejected wake"),
        prior_transcript,
    );
    let restored_summary_bytes =
        std::fs::read(child_session_dir.join("summary.json")).expect("restored summary");
    let restored_summary: crate::session::persistence::Summary =
        serde_json::from_slice(&restored_summary_bytes).expect("parse restored summary");
    assert_eq!(restored_summary_bytes, prior_summary_bytes);
    assert_eq!(
        restored_summary.current_model_id,
        prior_summary.current_model_id
    );
    assert_eq!(
        restored_summary.next_trace_turn,
        prior_summary.next_trace_turn
    );
    assert_eq!(restored_summary.attempt_id, prior_summary.attempt_id);
    assert!(parent_cmd_rx.try_recv().is_err());
    assert!(gateway_rx.try_recv().is_err());
}

#[tokio::test(flavor = "current_thread")]
async fn wake_setup_failures_preserve_prior_durable_state_and_lifecycle() {
    tokio::task::LocalSet::new()
        .run_until(async {
            assert_wake_setup_failure_preserves_prior_durable_state(|meta_dir| {
                SubagentSetupFailure::SamplingClient { meta_dir }
            })
            .await;
            let blocker = tempfile::NamedTempFile::new().expect("blocker");
            assert_wake_setup_failure_preserves_prior_durable_state(|meta_dir| {
                SubagentSetupFailure::Persistence {
                    meta_dir,
                    persistence_dir: blocker.path().to_path_buf(),
                }
            })
            .await;
        })
        .await;
}

fn configure_completion_harness(
    ctx: &mut SubagentSpawnContext,
    server: &xai_grok_test_support::MockInferenceServer,
    harness: RunShellChildHarnessConfig,
) {
    ctx.run_shell_child_harness = Some(harness);
    ctx.parent_session_id = "setup-parent".into();
    ctx.sampling_config.base_url = server.url();
    ctx.sampling_config.model = "test-model".into();
    ctx.sampling_config.api_backend = crate::sampling::ApiBackend::Responses;
    ctx.model_id = acp::ModelId::new("test-model");
}

async fn acknowledge_parent_usage(mut parent_cmd_rx: mpsc::UnboundedReceiver<SessionCommand>) {
    while let Some(command) = parent_cmd_rx.recv().await {
        if let SessionCommand::RecordSubagentUsage { respond_to, .. } = command {
            let _ = respond_to.send(());
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn unpublished_wake_completion_preserves_prior_durable_state_and_worktree() {
    xai_test_utils::require_git!();
    use crate::session::storage::StorageAdapter;
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };
    use xai_test_utils::git::{run_git, seed_repo_with_remote};

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let temp = tempfile::TempDir::new().expect("tempdir");
            let (repo, _remote) = seed_repo_with_remote(temp.path());
            let id = uuid::Uuid::now_v7().to_string();
            let worktree = temp.path().join("wake-worktree");
            xai_fast_worktree::WorktreeBuilder::new(&repo, &worktree)
                .create()
                .expect("worktree");
            let meta_dir = temp.path().join("meta");
            let mut prior_meta = prior_wake_meta(&id, "test-model");
            prior_meta.child_cwd = Some(worktree.to_string_lossy().into_owned());
            prior_meta.worktree_path = Some(worktree.to_string_lossy().into_owned());
            prior_meta.snapshot_ref = Some("refs/grok/subagents/prior".to_owned());
            let prior_head = run_git(&repo, &["rev-parse", "HEAD"]);
            let prior_ref = prior_meta.snapshot_ref.as_deref().expect("snapshot ref");
            run_git(&repo, &["update-ref", prior_ref, &prior_head]);
            assert!(write_subagent_meta(&meta_dir, &prior_meta));
            assert!(write_subagent_output(&meta_dir, "prior output"));

            let child_info = SessionInfo {
                id: acp::SessionId::new(id.clone()),
                cwd: worktree.to_string_lossy().into_owned(),
            };
            let storage = crate::session::storage::jsonl::JsonlStorageAdapter::with_root(
                crate::util::grok_home::grok_home(),
            );
            storage
                .init_session(&child_info, acp::ModelId::new("test-model"))
                .await
                .expect("session");
            storage
                .append_chat_message(
                    &child_info,
                    &xai_grok_sampling_types::conversation::ConversationItem::system(
                        "prior system",
                    ),
                )
                .await
                .expect("system message");
            storage
                .append_chat_message(
                    &child_info,
                    &xai_grok_sampling_types::conversation::ConversationItem::assistant(
                        "prior work",
                    ),
                )
                .await
                .expect("assistant message");

            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock server");
            let mut ctx = ctx_with_toggle(HashMap::new());
            let completion_harness = RunShellChildHarnessConfig::new(
                meta_dir.clone(),
                InitialAttemptBehavior::CompleteBeforeAdmission,
            );
            configure_completion_harness(&mut ctx, &server, completion_harness.clone());
            ctx.parent_cwd = repo.clone();
            let mut config = crate::agent::config::Config::default();
            config.feature_values.insert(
                crate::agent::config::Feature::SubagentWorktreeSnapshot,
                true,
            );
            ctx.agent_config = Some(config);
            let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
            ctx.parent_cmd_tx = Some(parent_cmd_tx);
            let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));
            let (gateway, mut gateway_rx) = test_gateway_with_receiver();
            let (command_tx, command_rx) =
                SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    command_rx,
                    RunShellChildTestRunner::new([ctx], true, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");
            assert!(
                backend
                    .spawn(auto_wake_test_request(&id), None)
                    .await
                    .expect("prior spawn")
                    .success
            );
            while gateway_rx.try_recv().is_ok() {}

            assert_eq!(
                backend
                    .send_active_message(
                        ActiveAgentMessageRequest::try_new(&id, "continue").expect("wake request")
                    )
                    .await,
                ActiveAgentMessageOutcome::NotActiveOrFinalizing
            );
            let restored = backend
                .query(&id, false, None)
                .await
                .expect("restored prior snapshot");
            assert!(matches!(
                restored.status,
                SubagentSnapshotStatus::Completed { ref output, .. }
                    if output == "prior output"
            ));
            drop(backend);
            coordinator.await.expect("coordinator");
            usage_ack.abort();

            let restored_meta: SubagentMeta = serde_json::from_str(
                &std::fs::read_to_string(meta_dir.join("meta.json")).expect("meta"),
            )
            .expect("metadata");
            assert_eq!(restored_meta.attempt_id, prior_meta.attempt_id);
            assert_eq!(restored_meta.status, prior_meta.status);
            assert_eq!(restored_meta.completed_at, prior_meta.completed_at);
            assert_eq!(restored_meta.snapshot_ref, prior_meta.snapshot_ref);
            assert_eq!(run_git(&repo, &["rev-parse", prior_ref]), prior_head);
            assert_eq!(
                read_subagent_output(&meta_dir).as_deref(),
                Some("prior output")
            );
            assert!(worktree.is_dir());
            assert!(
                std::iter::from_fn(|| gateway_rx.try_recv().ok()).all(|message| {
                    !matches!(
                        message,
                        xai_acp_lib::AcpClientMessage::ExtNotification(args)
                            if args.request.params.get().contains("subagent_spawned")
                    )
                }),
                "unpublished wake must not emit SubagentSpawned"
            );
        })
        .await;
}

/// Serial: the worktree base reads `$GROK_HOME` on every call, and `#[serial]` tests set it.
#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn ordinary_spawn_with_failed_metadata_write_persists_output_and_disposes_worktree() {
    xai_test_utils::require_git!();
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };
    use xai_test_utils::git::seed_repo_with_remote;

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let temp = tempfile::TempDir::new().expect("tempdir");
            let (repo, _remote) = seed_repo_with_remote(temp.path());
            let meta_dir = temp.path().join("meta");
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock server");
            server.set_response("ordinary output");
            let id = uuid::Uuid::now_v7().to_string();
            let mut ctx = ctx_with_toggle(HashMap::new());
            configure_completion_harness(
                &mut ctx,
                &server,
                RunShellChildHarnessConfig::new(meta_dir.clone(), InitialAttemptBehavior::Normal),
            );
            ctx.parent_cwd = repo;
            ctx.fail_start_metadata_write = true;
            let mut config = crate::agent::config::Config::default();
            config.feature_values.insert(
                crate::agent::config::Feature::SubagentWorktreeSnapshot,
                true,
            );
            ctx.agent_config = Some(config);
            let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
            ctx.parent_cmd_tx = Some(parent_cmd_tx);
            let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));
            let (gateway, _gateway_rx) = test_gateway_with_receiver();
            let (command_tx, command_rx) =
                SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    command_rx,
                    RunShellChildTestRunner::new([ctx], false, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");
            let mut request = auto_wake_test_request(&id);
            request.runtime_overrides.isolation =
                Some(xai_tool_types::SubagentIsolationMode::Worktree);
            let result = backend.spawn(request, None).await.expect("ordinary spawn");
            assert!(result.success);
            let output = result.output.to_string();
            assert_eq!(
                read_subagent_output(&meta_dir).as_deref(),
                Some(output.as_str())
            );
            let persisted: SubagentMeta = serde_json::from_str(
                &std::fs::read_to_string(meta_dir.join("meta.json")).expect("completion meta"),
            )
            .expect("metadata");
            assert_eq!(persisted.status, "completed");
            let worktree = persisted.worktree_path.as_deref().expect("worktree path");
            assert!(!std::path::Path::new(worktree).exists());
            assert!(persisted.snapshot_ref.is_some());

            drop(backend);
            coordinator.await.expect("coordinator");
            usage_ack.abort();
        })
        .await;
}

/// Serial: the worktree base reads `$GROK_HOME` on every call, and `#[serial]` tests set it.
#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn ordinary_spawn_disposes_worktree_when_only_remote_settings_enable_snapshot() {
    xai_test_utils::require_git!();
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };
    use xai_test_utils::git::seed_repo_with_remote;

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let temp = tempfile::TempDir::new().expect("tempdir");
            let (repo, _remote) = seed_repo_with_remote(temp.path());
            let meta_dir = temp.path().join("meta");
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock server");
            server.set_response("ordinary output");
            let id = uuid::Uuid::now_v7().to_string();
            let mut ctx = ctx_with_toggle(HashMap::new());
            configure_completion_harness(
                &mut ctx,
                &server,
                RunShellChildHarnessConfig::new(meta_dir.clone(), InitialAttemptBehavior::Normal),
            );
            ctx.parent_cwd = repo;
            ctx.remote_settings = Some(crate::util::config::RemoteSettings {
                subagent_worktree_snapshot_enabled: Some(true),
                ..Default::default()
            });
            let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
            ctx.parent_cmd_tx = Some(parent_cmd_tx);
            let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));
            let (gateway, _gateway_rx) = test_gateway_with_receiver();
            let (command_tx, command_rx) =
                SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    command_rx,
                    RunShellChildTestRunner::new([ctx], false, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");
            let mut request = auto_wake_test_request(&id);
            request.runtime_overrides.isolation =
                Some(xai_tool_types::SubagentIsolationMode::Worktree);
            let result = backend.spawn(request, None).await.expect("ordinary spawn");
            assert!(result.success);
            let persisted: SubagentMeta = serde_json::from_str(
                &std::fs::read_to_string(meta_dir.join("meta.json")).expect("completion meta"),
            )
            .expect("metadata");
            assert_eq!(persisted.status, "completed");
            let worktree = persisted.worktree_path.as_deref().expect("worktree path");
            assert!(
                !std::path::Path::new(worktree).exists(),
                "remote subagent_worktree_snapshot_enabled must reach the post-spawn dispose gate"
            );
            assert!(persisted.snapshot_ref.is_some());

            drop(backend);
            coordinator.await.expect("coordinator");
            usage_ack.abort();
        })
        .await;
}

/// The child's actor no longer binds itself; `run_shell_child` binds it once the actor is up,
/// ahead of the first turn, and teardown releases it.
#[tokio::test(flavor = "current_thread")]
async fn ordinary_spawn_binds_the_child_workspace_session_before_its_first_turn() {
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let temp = tempfile::TempDir::new().expect("tempdir");
            let meta_dir = temp.path().join("meta");
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock server");
            server.set_response("bound output");
            // Park the child's first turn at the model so its binding is observable mid-turn.
            server.hold_agent_completions();
            let id = uuid::Uuid::now_v7().to_string();
            let mut ctx = ctx_with_toggle(HashMap::new());
            configure_completion_harness(
                &mut ctx,
                &server,
                RunShellChildHarnessConfig::new(meta_dir.clone(), InitialAttemptBehavior::Normal),
            );
            ctx.parent_cwd = temp.path().to_path_buf();
            let workspace_ops = ctx.workspace_ops.clone();
            let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
            ctx.parent_cmd_tx = Some(parent_cmd_tx);
            let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));
            let (gateway, _gateway_rx) = test_gateway_with_receiver();
            let (command_tx, command_rx) =
                SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    command_rx,
                    RunShellChildTestRunner::new([ctx], false, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");
            let request = auto_wake_test_request(&id);
            let spawned =
                tokio::task::spawn_local(async move { backend.spawn(request, None).await });
            let first_turn_at_model = async {
                while server.request_count() == 0 {
                    tokio::task::yield_now().await;
                }
            };
            tokio::time::timeout(std::time::Duration::from_secs(30), first_turn_at_model)
                .await
                .expect("the child's first turn reaches the model");
            let workspace = workspace_ops
                .workspace_handle()
                .expect("local workspace ops");
            assert!(
                workspace.session(&id).is_some(),
                "the child's toolset is bound before its first turn dispatches"
            );
            server.release_agent_completions();
            let result = spawned.await.expect("spawn task").expect("ordinary spawn");
            assert!(result.success);
            assert!(
                workspace.session(&id).is_none(),
                "teardown releases the child's binding"
            );

            coordinator.await.expect("coordinator");
            usage_ack.abort();
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn unacked_wake_start_and_abort_fail_closed_without_parking_runner() {
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };

    let local = tokio::task::LocalSet::new();
    local
        .run_until(Box::pin(async {
            let meta_dir = tempfile::tempdir().expect("meta dir");
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock server");
            server.set_response("completed output");
            let id = uuid::Uuid::now_v7().to_string();
            let mut ordinary_ctx = ctx_with_toggle(HashMap::new());
            configure_completion_harness(
                &mut ordinary_ctx,
                &server,
                RunShellChildHarnessConfig::new(
                    meta_dir.path().to_path_buf(),
                    InitialAttemptBehavior::Normal,
                ),
            );
            let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
            ordinary_ctx.parent_cmd_tx = Some(parent_cmd_tx.clone());
            let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));
            let mut wake_ctx = ctx_with_toggle(HashMap::new());
            configure_completion_harness(
                &mut wake_ctx,
                &server,
                RunShellChildHarnessConfig::new(
                    meta_dir.path().to_path_buf(),
                    InitialAttemptBehavior::Normal,
                )
                .hold_wake_flush_acks(),
            );
            wake_ctx.parent_cmd_tx = Some(parent_cmd_tx);
            let child_cwd = ordinary_ctx.parent_cwd.to_string_lossy().into_owned();
            let (gateway, mut gateway_rx) = test_gateway_with_receiver();
            let (command_tx, command_rx) =
                SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    command_rx,
                    RunShellChildTestRunner::new([ordinary_ctx, wake_ctx], false, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");
            let ordinary = backend
                .spawn(auto_wake_test_request(&id), None)
                .await
                .expect("ordinary spawn");
            assert!(
                ordinary.success,
                "ordinary spawn failed: {:?}",
                ordinary.error
            );
            let child_info = SessionInfo {
                id: acp::SessionId::new(id.clone()),
                cwd: child_cwd,
            };
            let child_session_dir = crate::session::persistence::session_dir(&child_info);
            let prior_transcript = std::fs::read(child_session_dir.join("chat_history.jsonl"))
                .expect("prior transcript");
            let prior_summary: crate::session::persistence::Summary = serde_json::from_slice(
                &std::fs::read(child_session_dir.join("summary.json")).expect("prior summary"),
            )
            .expect("parse prior summary");
            let prior_meta =
                std::fs::read(meta_dir.path().join("meta.json")).expect("prior metadata");
            while gateway_rx.try_recv().is_ok() {}

            let wake = backend
                .send_active_message(
                    ActiveAgentMessageRequest::try_new(&id, "continue").expect("wake request"),
                )
                .await;
            assert_eq!(wake, ActiveAgentMessageOutcome::NotActiveOrFinalizing);
            let restored = backend
                .query(&id, true, Some(60_000))
                .await
                .expect("restored prior snapshot");
            assert!(matches!(
                restored.status,
                SubagentSnapshotStatus::Completed { ref output, .. }
                    if output == "completed output"
            ));
            assert_eq!(
                std::fs::read(child_session_dir.join("chat_history.jsonl"))
                    .expect("transcript after timeout"),
                prior_transcript
            );
            assert_eq!(
                std::fs::read(meta_dir.path().join("meta.json")).expect("metadata after timeout"),
                prior_meta
            );
            let restored_summary: crate::session::persistence::Summary = serde_json::from_slice(
                &std::fs::read(child_session_dir.join("summary.json"))
                    .expect("summary after timeout"),
            )
            .expect("parse summary after timeout");
            assert_eq!(restored_summary.attempt_id, prior_summary.attempt_id);
            assert_eq!(
                restored_summary.next_trace_turn,
                prior_summary.next_trace_turn
            );
            assert!(
                std::iter::from_fn(|| gateway_rx.try_recv().ok()).all(|message| {
                    !matches!(
                        message,
                        xai_acp_lib::AcpClientMessage::ExtNotification(args)
                            if args.request.params.get().contains("subagent_spawned")
                    )
                }),
                "timed-out wake must not publish a new lifecycle"
            );

            drop(backend);
            coordinator.await.expect("coordinator");
            usage_ack.abort();
        }))
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn rejected_deferred_start_restores_prior_without_publication() {
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };

    tokio::task::LocalSet::new()
        .run_until(Box::pin(async {
            let meta_dir = tempfile::tempdir().expect("meta dir");
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock server");
            server.set_response("completed output");
            let id = uuid::Uuid::now_v7().to_string();
            let mut ordinary_ctx = ctx_with_toggle(HashMap::new());
            configure_completion_harness(
                &mut ordinary_ctx,
                &server,
                RunShellChildHarnessConfig::new(
                    meta_dir.path().to_path_buf(),
                    InitialAttemptBehavior::Normal,
                ),
            );
            let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
            ordinary_ctx.parent_cmd_tx = Some(parent_cmd_tx.clone());
            let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));
            let child_cwd = ordinary_ctx.parent_cwd.to_string_lossy().into_owned();
            let mut wake_ctx = ctx_with_toggle(HashMap::new());
            configure_completion_harness(
                &mut wake_ctx,
                &server,
                RunShellChildHarnessConfig::new(
                    meta_dir.path().to_path_buf(),
                    InitialAttemptBehavior::Normal,
                )
                .reject_deferred_start_commit(),
            );
            wake_ctx.parent_cmd_tx = Some(parent_cmd_tx);
            let (gateway, mut gateway_rx) = test_gateway_with_receiver();
            let (command_tx, command_rx) =
                SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    command_rx,
                    RunShellChildTestRunner::new([ordinary_ctx, wake_ctx], false, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");
            let ordinary = backend
                .spawn(auto_wake_test_request(&id), None)
                .await
                .expect("ordinary spawn");
            assert!(
                ordinary.success,
                "ordinary spawn failed: {:?}",
                ordinary.error
            );
            let child_info = SessionInfo {
                id: acp::SessionId::new(id.clone()),
                cwd: child_cwd,
            };
            let child_session_dir = crate::session::persistence::session_dir(&child_info);
            let prior_summary =
                std::fs::read(child_session_dir.join("summary.json")).expect("prior summary");
            let prior_meta =
                std::fs::read(meta_dir.path().join("meta.json")).expect("prior metadata");
            assert!(write_subagent_output(
                meta_dir.path(),
                "prior output sentinel"
            ));
            while gateway_rx.try_recv().is_ok() {}

            assert_eq!(
                backend
                    .send_active_message(
                        ActiveAgentMessageRequest::try_new(&id, "continue").expect("wake request")
                    )
                    .await,
                ActiveAgentMessageOutcome::NotActiveOrFinalizing
            );
            let restored = backend
                .query(&id, true, Some(60_000))
                .await
                .expect("restored prior completion");
            assert!(
                matches!(restored.status, SubagentSnapshotStatus::Completed { .. }),
                "expected restored completion, got {:?}",
                restored.status
            );
            assert_eq!(
                std::fs::read(meta_dir.path().join("meta.json")).expect("restored metadata"),
                prior_meta
            );
            assert_eq!(
                std::fs::read(child_session_dir.join("summary.json")).expect("restored summary"),
                prior_summary
            );
            assert_eq!(
                read_subagent_output(meta_dir.path()).as_deref(),
                Some("prior output sentinel")
            );
            assert!(
                std::iter::from_fn(|| gateway_rx.try_recv().ok()).all(|message| {
                    !matches!(
                        message,
                        xai_acp_lib::AcpClientMessage::ExtNotification(args)
                            if args.request.params.get().contains("subagent_spawned")
                    )
                }),
                "rejected settle must not publish SubagentSpawned"
            );

            drop(backend);
            coordinator.await.expect("coordinator");
            usage_ack.abort();
        }))
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn started_wake_with_failed_metadata_write_preserves_prior_durable_artifacts() {
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };

    let local = tokio::task::LocalSet::new();
    local
        .run_until(Box::pin(async {
            let meta_dir = tempfile::tempdir().expect("meta dir");
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock server");
            server.set_response("completed output");
            let id = uuid::Uuid::now_v7().to_string();
            let mut ordinary_ctx = ctx_with_toggle(HashMap::new());
            configure_completion_harness(
                &mut ordinary_ctx,
                &server,
                RunShellChildHarnessConfig::new(
                    meta_dir.path().to_path_buf(),
                    InitialAttemptBehavior::Normal,
                ),
            );
            let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
            ordinary_ctx.parent_cmd_tx = Some(parent_cmd_tx.clone());
            let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));
            let mut wake_ctx = ctx_with_toggle(HashMap::new());
            configure_completion_harness(
                &mut wake_ctx,
                &server,
                RunShellChildHarnessConfig::new(
                    meta_dir.path().to_path_buf(),
                    InitialAttemptBehavior::Normal,
                ),
            );
            wake_ctx.parent_cmd_tx = Some(parent_cmd_tx);
            wake_ctx.fail_start_metadata_write = true;
            let child_cwd = ordinary_ctx.parent_cwd.to_string_lossy().into_owned();
            let (gateway, mut gateway_rx) = test_gateway_with_receiver();
            let (command_tx, command_rx) =
                SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    command_rx,
                    RunShellChildTestRunner::new([ordinary_ctx, wake_ctx], false, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");
            let ordinary = backend
                .spawn(auto_wake_test_request(&id), None)
                .await
                .expect("ordinary spawn");
            assert!(
                ordinary.success,
                "ordinary spawn failed: {:?}",
                ordinary.error
            );
            let child_info = SessionInfo {
                id: acp::SessionId::new(id.clone()),
                cwd: child_cwd,
            };
            let child_session_dir = crate::session::persistence::session_dir(&child_info);
            let prior_summary: crate::session::persistence::Summary = serde_json::from_slice(
                &std::fs::read(child_session_dir.join("summary.json")).expect("prior summary"),
            )
            .expect("parse prior summary");
            let prior_meta =
                std::fs::read(meta_dir.path().join("meta.json")).expect("prior metadata");
            assert!(write_subagent_output(
                meta_dir.path(),
                "prior output sentinel"
            ));
            while gateway_rx.try_recv().is_ok() {}

            assert!(matches!(
                backend
                    .send_active_message(
                        ActiveAgentMessageRequest::try_new(&id, "continue").expect("wake request")
                    )
                    .await,
                ActiveAgentMessageOutcome::Accepted { .. }
            ));
            let wake = backend
                .query(&id, true, Some(60_000))
                .await
                .expect("wake completion");
            assert!(matches!(
                wake.status,
                SubagentSnapshotStatus::Completed { .. }
            ));

            assert_eq!(
                std::fs::read(meta_dir.path().join("meta.json")).expect("restored metadata"),
                prior_meta,
            );
            assert_eq!(
                read_subagent_output(meta_dir.path()).as_deref(),
                Some("prior output sentinel"),
            );
            let restored_summary: crate::session::persistence::Summary = serde_json::from_slice(
                &std::fs::read(child_session_dir.join("summary.json")).expect("restored summary"),
            )
            .expect("parse restored summary");
            assert_eq!(
                restored_summary.next_trace_turn,
                prior_summary.next_trace_turn.saturating_add(1)
            );
            assert_ne!(restored_summary.attempt_id, prior_summary.attempt_id);
            assert!(
                restored_summary
                    .attempt_id
                    .as_deref()
                    .and_then(xai_message_delivery_core::AttemptId::parse)
                    .is_some()
            );

            drop(backend);
            coordinator.await.expect("coordinator");
            usage_ack.abort();
        }))
        .await;
}

/// Runs one real child spawn to completion against the mock model; returns its first agent request body.
/// The registry is both the process snapshot (a task child's) and the parent session's (a workflow child's).
async fn first_child_request_body(
    owner: SubagentOwner,
    parent_cwd: std::path::PathBuf,
    registry: Option<std::sync::Arc<xai_grok_agent::plugins::PluginRegistry>>,
) -> serde_json::Value {
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };
    const TASK: &str = "K1 probe task: list the folder.";
    let meta = tempfile::TempDir::new().expect("meta dir");
    let server = xai_grok_test_support::MockInferenceServer::start()
        .await
        .expect("mock server");
    server.set_response("probe output");
    let mut ctx = ctx_with_toggle(HashMap::new());
    configure_completion_harness(
        &mut ctx,
        &server,
        RunShellChildHarnessConfig::new(meta.path().to_path_buf(), InitialAttemptBehavior::Normal),
    );
    ctx.parent_cwd = parent_cwd;
    ctx.plugin_registry = registry.clone();
    ctx.parent_plugin_registry = registry;
    let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
    ctx.parent_cmd_tx = Some(parent_cmd_tx);
    let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));
    let (gateway, _gateway_rx) = test_gateway_with_receiver();
    let (command_tx, command_rx) = SubagentCoordinator::<RunShellChildTestRunner>::channel();
    let coordinator = tokio::task::spawn_local(
        SubagentCoordinator::from_channel(
            command_rx,
            RunShellChildTestRunner::new([ctx], false, gateway),
            CoordinatorConfig::default(),
        )
        .run(),
    );
    let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");
    let mut request = auto_wake_test_request(&uuid::Uuid::now_v7().to_string());
    request.prompt = TASK.to_owned();
    request.owner = owner;
    let result = backend.spawn(request, None).await.expect("child spawn");
    assert!(result.success, "child run: {:?}", result.output);
    drop(backend);
    coordinator.await.expect("coordinator");
    usage_ack.abort();
    server
        .request_bodies()
        .into_iter()
        .filter(|body| {
            body.pointer("/tool_choice/name")
                .and_then(|name| name.as_str())
                != Some("session_title")
        })
        .find(|body| body.to_string().contains(TASK))
        .expect("the child's first agent request reached the model")
}

/// Mutation that turns it red: drop the `start_workflow_child` call in `spawn_session_actor`
/// (the workflow child's first request then has no skill path).
#[tokio::test(flavor = "current_thread")]
async fn workflow_child_first_request_lists_parent_skills() {
    use xai_grok_agent::plugins::SharedPluginRegistryHandle;
    use xai_grok_agent::plugins::discovery::DiscoveryConfig;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let workdir = tempfile::TempDir::new().expect("workdir");
            let plugin_dir = workdir.path().join("probe-plugin");
            let skill_dir = plugin_dir.join("skills").join("probe-web");
            std::fs::create_dir_all(&skill_dir).expect("plugin skill dir");
            std::fs::write(plugin_dir.join("plugin.json"), r#"{"name":"probe-plugin"}"#)
                .expect("plugin manifest");
            std::fs::write(
                skill_dir.join("SKILL.md"),
                "---\nname: probe-web\ndescription: Searches the web.\n---\n\nRun the search.\n",
            )
            .expect("plugin skill");
            let registry = SharedPluginRegistryHandle::new(None, Vec::new()).build_for_cwd(
                workdir.path(),
                &DiscoveryConfig::default(),
                &[plugin_dir],
                false,
            );
            assert!(registry.is_some(), "session plugin dir must build a registry");
            let skill_path = "probe-plugin/skills/probe-web/SKILL.md";
            let input_with_skill = |body: &serde_json::Value| -> Vec<(String, usize)> {
                body["input"]
                    .as_array()
                    .expect("responses input")
                    .iter()
                    .filter(|item| item.to_string().contains(skill_path))
                    .map(|item| {
                        (
                            item["role"].as_str().unwrap_or_default().to_owned(),
                            item.to_string().matches(skill_path).count(),
                        )
                    })
                    .collect()
            };

            let workflow_body = first_child_request_body(
                SubagentOwner::workflow("wf_k1"),
                workdir.path().to_path_buf(),
                registry.clone(),
            )
            .await;
            assert_eq!(
                input_with_skill(&workflow_body),
                vec![("user".to_owned(), 1)],
                "a workflow child's first request lists the parent's skill once, in a user reminder: {workflow_body}"
            );

            let task_body = first_child_request_body(
                SubagentOwner::Task,
                workdir.path().to_path_buf(),
                registry,
            )
            .await;
            assert!(
                input_with_skill(&task_body).is_empty(),
                "a task child keeps its old start: {task_body}"
            );
        })
        .await;
}

/// Mutations that turn it red: pass no label from `run_shell_child` (the title becomes the prompt's words),
/// and keep the model title call for children.
#[tokio::test(flavor = "current_thread")]
async fn child_title_is_its_description_with_no_title_call() {
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };
    tokio::task::LocalSet::new()
        .run_until(async {
            let workdir = tempfile::TempDir::new().expect("workdir");
            let meta = tempfile::TempDir::new().expect("meta dir");
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock server");
            server.set_response("label probe output");
            let mut ctx = ctx_with_toggle(HashMap::new());
            configure_completion_harness(
                &mut ctx,
                &server,
                RunShellChildHarnessConfig::new(
                    meta.path().to_path_buf(),
                    InitialAttemptBehavior::Normal,
                ),
            );
            ctx.parent_cwd = workdir.path().to_path_buf();
            let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
            ctx.parent_cmd_tx = Some(parent_cmd_tx);
            let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));
            let (gateway, _gateway_rx) = test_gateway_with_receiver();
            let (command_tx, command_rx) =
                SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    command_rx,
                    RunShellChildTestRunner::new([ctx], false, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");
            let id = uuid::Uuid::now_v7().to_string();
            let mut request = auto_wake_test_request(&id);
            request.prompt = "Walk the folder and name each file you find in it".to_owned();
            request.description = "track:alpha".to_owned();
            let result = backend.spawn(request, None).await.expect("child spawn");
            assert!(result.success, "child run: {:?}", result.error);
            drop(backend);
            coordinator.await.expect("coordinator");
            usage_ack.abort();

            let child_dir = crate::session::persistence::session_dir(&SessionInfo {
                id: acp::SessionId::new(id),
                cwd: workdir.path().to_string_lossy().into_owned(),
            });
            let summary: crate::session::persistence::Summary = serde_json::from_slice(
                &std::fs::read(child_dir.join("summary.json")).expect("child summary"),
            )
            .expect("parse child summary");
            assert_eq!(summary.display_title(), "track:alpha");
            let title_requests = server
                .request_bodies()
                .into_iter()
                .filter(|body| body.to_string().contains("session_title"))
                .count();
            assert_eq!(title_requests, 0);
        })
        .await;
}

/// A reads a file; B resumes A and reads it again; C resumes A and its first model call is refused.
/// Mutations that turn it red: report the lifetime counts (B: 2 tool calls, 2 turns), snapshot after the first prompt
/// (B: 0 turns), snapshot at the end (B: 0 and 0), and gate the token report on the attempt's own tool calls (C: 0 tokens).
#[tokio::test(flavor = "current_thread")]
async fn resumed_child_reports_only_its_own_counts() {
    use crate::session::storage::StorageAdapter;
    use xai_grok_test_support::{Conversation, MockToolCall, StatusFailure, Tool};
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };
    tokio::task::LocalSet::new()
        .run_until(async {
            let workdir = tempfile::TempDir::new().expect("workdir");
            std::fs::write(workdir.path().join("AGENTS.md"), "Keep answers short.\n")
                .expect("project instructions");
            // AGENTS.md loads only in a trusted folder. A #[serial] trust test that sets
            // GROK_TEST_VERSION turns the gate on for the whole process, so pin the verdict.
            crate::agent::folder_trust::record_for_test(workdir.path(), true);
            let notes = workdir.path().join("notes.txt");
            std::fs::write(&notes, "probe notes\n").expect("notes");
            let read_notes = || {
                MockToolCall::new(
                    Tool::Read,
                    serde_json::json!({ "target_file": notes.to_string_lossy() }),
                )
            };
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock server");
            server.set_conversations([
                Conversation::nth(1).calls([read_notes()]).reply("A done"),
                Conversation::nth(2).calls([read_notes()]).reply("B done"),
                Conversation::nth(3)
                    .refuse(StatusFailure::new(400))
                    .reply("C never answers"),
            ]);
            let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
            let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));
            let metas: Vec<tempfile::TempDir> = (0..3)
                .map(|_| tempfile::TempDir::new().expect("meta dir"))
                .collect();
            let contexts: Vec<SubagentSpawnContext> = metas
                .iter()
                .map(|meta| {
                    let mut ctx = ctx_with_toggle(HashMap::new());
                    configure_completion_harness(
                        &mut ctx,
                        &server,
                        RunShellChildHarnessConfig::new(
                            meta.path().to_path_buf(),
                            InitialAttemptBehavior::Normal,
                        ),
                    );
                    ctx.parent_cwd = workdir.path().to_path_buf();
                    ctx.parent_cmd_tx = Some(parent_cmd_tx.clone());
                    ctx
                })
                .collect();
            drop(parent_cmd_tx);
            let (gateway, mut gateway_rx) = test_gateway_with_receiver();
            let (command_tx, command_rx) =
                SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    command_rx,
                    RunShellChildTestRunner::new(contexts, false, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");
            let request = |id: &str, prompt: &str, resume_from: Option<&str>| {
                let mut request = auto_wake_test_request(id);
                request.prompt = prompt.to_owned();
                request.resume_from = resume_from.map(str::to_owned);
                request.run_in_background = false;
                request
            };
            let [a_id, b_id, c_id] = [(); 3].map(|()| uuid::Uuid::now_v7().to_string());

            let a = backend
                .spawn(request(&a_id, "Read the notes file, then say done.", None), None)
                .await
                .expect("A spawn");
            assert!(a.success, "A: {:?}", a.error);
            assert_eq!((a.turns, a.tool_calls), (1, 1));
            let a_history = crate::session::storage::jsonl::JsonlStorageAdapter::with_root(
                crate::util::grok_home::grok_home(),
            )
            .load_session_without_updates(&SessionInfo {
                id: acp::SessionId::new(a_id.clone()),
                cwd: workdir.path().to_string_lossy().into_owned(),
            })
            .await
            .expect("A history")
            .chat_history;
            let a_users = a_history
                .iter()
                .filter(|item| {
                    matches!(
                        item,
                        xai_grok_sampling_types::conversation::ConversationItem::User(_)
                    )
                })
                .count();
            assert!(
                a_users >= 2,
                "the resume seed counts A's user items minus one, so B must start at turn 1 or later: {a_users}"
            );

            let b = backend
                .spawn(
                    request(&b_id, "Read the notes again, then say done.", Some(&a_id)),
                    None,
                )
                .await
                .expect("B spawn");
            assert!(b.success, "B: {:?}", b.error);
            assert_eq!((b.turns, b.tool_calls), (1, 1));

            let c = backend
                .spawn(request(&c_id, "Say done.", Some(&a_id)), None)
                .await
                .expect("C spawn");
            assert!(!c.success, "C must fail on the refused call");
            assert_eq!((c.turns, c.tool_calls), (1, 0));
            drop(backend);
            coordinator.await.expect("coordinator");
            usage_ack.abort();
            let unserved: Vec<String> = server
                .finish_scripts()
                .iter()
                .map(ToString::to_string)
                .collect();
            assert_eq!(unserved, ["conversation 3: 0 of 1 entries served"]);

            let mut finished = HashMap::new();
            while let Ok(message) = gateway_rx.try_recv() {
                let xai_acp_lib::AcpClientMessage::ExtNotification(args) = message else {
                    continue;
                };
                let Ok(notification) =
                    serde_json::from_str::<SessionNotification>(args.request.params.get())
                else {
                    continue;
                };
                if let SessionUpdate::SubagentFinished {
                    subagent_id,
                    turns,
                    tool_calls,
                    tokens_used,
                    ..
                } = notification.update
                {
                    finished.insert(subagent_id, (turns, tool_calls, tokens_used));
                }
            }
            assert_eq!((finished[&a_id].0, finished[&a_id].1), (1, 1));
            assert_eq!((finished[&b_id].0, finished[&b_id].1), (1, 1));
            assert_eq!((finished[&c_id].0, finished[&c_id].1), (1, 0));
            assert!(
                finished[&c_id].2 > 0,
                "a failed resume still reports its inherited context: {:?}",
                finished[&c_id]
            );
        })
        .await;
}

/// A reads a file and answers (two model calls); B resumes A and does the same.
/// Mutations that turn it red: bill the context size (A: the last call only), read the child's usage.json,
/// which a resume copies (B: A's calls too), and send the billed sum as tokens_used.
#[tokio::test(flavor = "current_thread")]
async fn finish_line_bills_one_attempt() {
    use xai_grok_test_support::{Conversation, MockToolCall, Tool, UsageReport};
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };
    tokio::task::LocalSet::new()
        .run_until(async {
            let workdir = tempfile::TempDir::new().expect("workdir");
            let notes = workdir.path().join("notes.txt");
            std::fs::write(&notes, "probe notes\n").expect("notes");
            let read_notes = || {
                MockToolCall::new(
                    Tool::Read,
                    serde_json::json!({ "target_file": notes.to_string_lossy() }),
                )
            };
            let answer = |prompt_tokens, completion_tokens| UsageReport {
                prompt_tokens,
                completion_tokens,
                cost_usd_ticks: None,
            };
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock server");
            server.set_conversations([
                Conversation::nth(1)
                    .calls([read_notes()])
                    .usage(answer(1000, 7))
                    .reply("A done"),
                Conversation::nth(2)
                    .calls([read_notes()])
                    .usage(answer(2000, 9))
                    .reply("B done"),
            ]);
            let tool_call_tokens = 10 + 5;
            let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
            let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));
            let metas: Vec<tempfile::TempDir> = (0..2)
                .map(|_| tempfile::TempDir::new().expect("meta dir"))
                .collect();
            let contexts: Vec<SubagentSpawnContext> = metas
                .iter()
                .map(|meta| {
                    let mut ctx = ctx_with_toggle(HashMap::new());
                    configure_completion_harness(
                        &mut ctx,
                        &server,
                        RunShellChildHarnessConfig::new(
                            meta.path().to_path_buf(),
                            InitialAttemptBehavior::Normal,
                        ),
                    );
                    ctx.parent_cwd = workdir.path().to_path_buf();
                    ctx.parent_cmd_tx = Some(parent_cmd_tx.clone());
                    ctx
                })
                .collect();
            drop(parent_cmd_tx);
            let (gateway, mut gateway_rx) = test_gateway_with_receiver();
            let (command_tx, command_rx) =
                SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    command_rx,
                    RunShellChildTestRunner::new(contexts, false, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");
            let request = |id: &str, prompt: &str, resume_from: Option<&str>| {
                let mut request = auto_wake_test_request(id);
                request.prompt = prompt.to_owned();
                request.resume_from = resume_from.map(str::to_owned);
                request.run_in_background = false;
                request
            };
            let [a_id, b_id] = [(); 2].map(|()| uuid::Uuid::now_v7().to_string());

            let a = backend
                .spawn(request(&a_id, "Read the notes file, then say done.", None), None)
                .await
                .expect("A spawn");
            assert!(a.success, "A: {:?}", a.error);
            let b = backend
                .spawn(
                    request(&b_id, "Read the notes again, then say done.", Some(&a_id)),
                    None,
                )
                .await
                .expect("B spawn");
            assert!(b.success, "B: {:?}", b.error);
            drop(backend);
            coordinator.await.expect("coordinator");
            usage_ack.abort();
            assert_eq!(server.finish_scripts(), Vec::new());

            let mut finished = HashMap::new();
            while let Ok(message) = gateway_rx.try_recv() {
                let xai_acp_lib::AcpClientMessage::ExtNotification(args) = message else {
                    continue;
                };
                let Ok(notification) =
                    serde_json::from_str::<SessionNotification>(args.request.params.get())
                else {
                    continue;
                };
                if let SessionUpdate::SubagentFinished {
                    subagent_id,
                    tokens_used,
                    total_tokens_used,
                    ..
                } = notification.update
                {
                    finished.insert(subagent_id, (tokens_used, total_tokens_used));
                }
            }
            assert_eq!(finished[&a_id], (1007, tool_call_tokens + 1007));
            assert_eq!(finished[&b_id], (2009, tool_call_tokens + 2009));
            assert_eq!(
                (a.total_tokens_used, b.total_tokens_used),
                (tool_call_tokens + 1007, tool_call_tokens + 2009)
            );
            let mut stored: Vec<Option<u64>> = metas
                .iter()
                .map(|meta| {
                    let data = std::fs::read_to_string(meta.path().join("meta.json"))
                        .expect("terminal meta");
                    serde_json::from_str::<SubagentMeta>(&data)
                        .expect("meta parses")
                        .total_tokens_used
                })
                .collect();
            stored.sort();
            assert_eq!(
                stored,
                vec![
                    Some(tool_call_tokens + 1007),
                    Some(tool_call_tokens + 2009)
                ],
                "meta.json keeps each attempt's billed total"
            );
        })
        .await;
}

/// While the parent holds the usage ack, the output and the terminal meta (with its billed total) are already on disk.
#[tokio::test(flavor = "current_thread")]
async fn terminal_save_precedes_the_parent_usage_ack() {
    use xai_grok_test_support::{Conversation, UsageReport};
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };
    tokio::task::LocalSet::new()
        .run_until(async {
            let workdir = tempfile::TempDir::new().expect("workdir");
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock server");
            server.set_conversations([Conversation::nth(1)
                .usage(UsageReport {
                    prompt_tokens: 1000,
                    completion_tokens: 7,
                    cost_usd_ticks: None,
                })
                .reply("A done")]);
            let meta = tempfile::TempDir::new().expect("meta dir");
            let meta_dir = meta.path().to_path_buf();
            let (parent_cmd_tx, mut parent_cmd_rx) = mpsc::unbounded_channel();
            let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
            let usage_ack = tokio::task::spawn_local(async move {
                let mut seen_tx = Some(seen_tx);
                while let Some(command) = parent_cmd_rx.recv().await {
                    if let SessionCommand::RecordSubagentUsage { respond_to, .. } = command {
                        if let Some(seen_tx) = seen_tx.take() {
                            let stored = std::fs::read_to_string(meta_dir.join("meta.json"))
                                .ok()
                                .and_then(|data| serde_json::from_str::<SubagentMeta>(&data).ok())
                                .map(|meta| (meta.status, meta.total_tokens_used));
                            let _ = seen_tx.send((stored, meta_dir.join("output.json").exists()));
                        }
                        let _ = respond_to.send(());
                    }
                }
            });
            let mut ctx = ctx_with_toggle(HashMap::new());
            configure_completion_harness(
                &mut ctx,
                &server,
                RunShellChildHarnessConfig::new(
                    meta.path().to_path_buf(),
                    InitialAttemptBehavior::Normal,
                ),
            );
            ctx.parent_cwd = workdir.path().to_path_buf();
            ctx.parent_cmd_tx = Some(parent_cmd_tx);
            let (gateway, _gateway_rx) = test_gateway_with_receiver();
            let (command_tx, command_rx) =
                SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    command_rx,
                    RunShellChildTestRunner::new(vec![ctx], false, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");
            let id = uuid::Uuid::now_v7().to_string();
            let mut request = auto_wake_test_request(&id);
            request.prompt = "Say done.".to_owned();
            request.run_in_background = false;
            let a = backend.spawn(request, None).await.expect("spawn");
            assert!(a.success, "A: {:?}", a.error);
            drop(backend);
            coordinator.await.expect("coordinator");
            usage_ack.abort();
            assert_eq!(server.finish_scripts(), Vec::new());

            let seen = seen_rx.await.expect("usage was reported");
            assert_eq!(
                seen,
                (
                    Some(("completed".to_owned(), Some(a.total_tokens_used))),
                    true
                ),
                "at the usage report: (meta status and billed total, output saved)"
            );
            assert!(a.total_tokens_used > 0);
        })
        .await;
}

/// A is a one-attempt workflow agent; B (a Task), S (a script `resume_from`) and R (A's contract retry) all resume A.
/// Mutations that turn it red: send no retry_of (R: none), send resume_from as retry_of (B and S: A),
/// and send the run id as retry_of (A: the run id).
#[tokio::test(flavor = "current_thread")]
async fn retry_spawn_names_the_attempt_it_retries() {
    use xai_grok_test_support::Conversation;
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };
    tokio::task::LocalSet::new()
        .run_until(async {
            let workdir = tempfile::TempDir::new().expect("workdir");
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock server");
            server.set_conversations([
                Conversation::nth(1).reply("A done"),
                Conversation::nth(2).reply("B done"),
                Conversation::nth(3).reply("S done"),
                Conversation::nth(4).reply("R done"),
            ]);
            let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
            let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));
            let metas: Vec<tempfile::TempDir> = (0..4)
                .map(|_| tempfile::TempDir::new().expect("meta dir"))
                .collect();
            let contexts: Vec<SubagentSpawnContext> = metas
                .iter()
                .map(|meta| {
                    let mut ctx = ctx_with_toggle(HashMap::new());
                    configure_completion_harness(
                        &mut ctx,
                        &server,
                        RunShellChildHarnessConfig::new(
                            meta.path().to_path_buf(),
                            InitialAttemptBehavior::Normal,
                        ),
                    );
                    ctx.parent_cwd = workdir.path().to_path_buf();
                    ctx.parent_cmd_tx = Some(parent_cmd_tx.clone());
                    ctx
                })
                .collect();
            drop(parent_cmd_tx);
            let (gateway, mut gateway_rx) = test_gateway_with_receiver();
            let (command_tx, command_rx) =
                SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    command_rx,
                    RunShellChildTestRunner::new(contexts, false, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");
            let [a_id, b_id, s_id, r_id] = [(); 4].map(|()| uuid::Uuid::now_v7().to_string());
            let spawns = [
                (&a_id, None, SubagentOwner::workflow("wf_retry")),
                (&b_id, Some(&a_id), SubagentOwner::Task),
                (&s_id, Some(&a_id), SubagentOwner::workflow("wf_retry")),
                (
                    &r_id,
                    Some(&a_id),
                    SubagentOwner::workflow_retry("wf_retry", a_id.clone()),
                ),
            ];
            for (id, resume_from, owner) in spawns {
                let mut request = auto_wake_test_request(id);
                request.prompt = "Say done.".to_owned();
                request.resume_from = resume_from.cloned();
                request.owner = owner;
                request.run_in_background = false;
                let result = backend.spawn(request, None).await.expect("spawn");
                assert!(result.success, "{id}: {:?}", result.error);
            }
            drop(backend);
            coordinator.await.expect("coordinator");
            usage_ack.abort();
            assert_eq!(server.finish_scripts(), Vec::new());

            let mut spawned = HashMap::new();
            while let Ok(message) = gateway_rx.try_recv() {
                let xai_acp_lib::AcpClientMessage::ExtNotification(args) = message else {
                    continue;
                };
                let Ok(notification) =
                    serde_json::from_str::<SessionNotification>(args.request.params.get())
                else {
                    continue;
                };
                if let SessionUpdate::SubagentSpawned {
                    subagent_id,
                    resumed_from,
                    retry_of,
                    ..
                } = notification.update
                {
                    spawned.insert(subagent_id, (resumed_from, retry_of));
                }
            }
            assert_eq!(spawned[&a_id], (None, None));
            assert_eq!(spawned[&b_id], (Some(a_id.clone()), None));
            assert_eq!(spawned[&s_id], (Some(a_id.clone()), None));
            assert_eq!(spawned[&r_id], (Some(a_id.clone()), Some(a_id.clone())));
        })
        .await;
}

/// End-to-end `run_shell_child` regression test for scoped subagent memory (`memory: project`):
/// 1. First spawn with no `MEMORY.md` receives `<agent-memory>` with the resolved directory and
///    `MEMORY.md` path in its sampled system prompt, and initializes the directory on disk.
/// 2. After writing `MEMORY.md` at that path, a subsequent spawn receives the saved note in
///    `<agent-memory>`.
#[tokio::test(flavor = "current_thread")]
async fn run_shell_child_scoped_memory_fresh_then_saved_notes() {
    use xai_grok_agent::config::{AgentDefinition, MemoryScope};
    use xai_grok_test_support::Conversation;
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };

    tokio::task::LocalSet::new()
        .run_until(async {
            let workdir = tempfile::TempDir::new().expect("workdir");
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock server");
            server.set_conversations([
                Conversation::nth(1).reply("first run done"),
                Conversation::nth(2).reply("second run done"),
            ]);
            let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
            let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));

            let agent_name = "scoped-project-agent";
            let mut scoped_def = AgentDefinition::general_purpose();
            scoped_def.name = agent_name.to_owned();
            scoped_def.memory = Some(MemoryScope::Project);
            scoped_def.prompt_body = Some("Inspect project state.".to_owned());

            let metas: Vec<tempfile::TempDir> = (0..2)
                .map(|_| tempfile::TempDir::new().expect("meta dir"))
                .collect();
            let contexts: Vec<SubagentSpawnContext> = metas
                .iter()
                .map(|meta| {
                    let mut ctx = ctx_with_toggle(HashMap::new());
                    configure_completion_harness(
                        &mut ctx,
                        &server,
                        RunShellChildHarnessConfig::new(
                            meta.path().to_path_buf(),
                            InitialAttemptBehavior::Normal,
                        ),
                    );
                    ctx.parent_cwd = workdir.path().to_path_buf();
                    ctx.parent_cmd_tx = Some(parent_cmd_tx.clone());
                    let mut cfg = crate::agent::config::Config::default();
                    cfg.cli_agents = vec![scoped_def.clone()];
                    ctx.agent_config = Some(cfg);
                    ctx
                })
                .collect();
            drop(parent_cmd_tx);

            let (gateway, _gateway_rx) = test_gateway_with_receiver();
            let (command_tx, command_rx) =
                SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    command_rx,
                    RunShellChildTestRunner::new(contexts, false, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");

            let expected_dir = MemoryScope::Project
                .resolve_dir(agent_name, workdir.path())
                .path;
            let memory_md = expected_dir.join("MEMORY.md");
            assert!(!expected_dir.exists());

            // Spawn 1: fresh scoped subagent (no MEMORY.md yet).
            let mut first_req = auto_wake_test_request(&uuid::Uuid::now_v7().to_string());
            first_req.subagent_type = agent_name.to_owned();
            first_req.prompt = "Check memory path.".to_owned();
            first_req.run_in_background = false;
            let first_res = backend.spawn(first_req, None).await.expect("first spawn");
            assert!(first_res.success, "first spawn failed: {:?}", first_res.error);
            assert!(
                expected_dir.is_dir(),
                "fresh scoped subagent spawn must initialize memory dir on disk"
            );

            let first_sys = server
                .conversation(1)
                .expect("first conversation recorded")
                .first_system_prompt()
                .expect("first system prompt")
                .to_owned();
            assert!(first_sys.contains("<agent-memory>"), "{first_sys}");
            assert!(
                first_sys.contains(&format!("Memory directory: {}", expected_dir.display())),
                "first spawn system prompt missing resolved memory dir: {first_sys}"
            );
            assert!(
                first_sys.contains(&memory_md.display().to_string()),
                "first spawn system prompt missing MEMORY.md path: {first_sys}"
            );

            // Persist a note at the resolved MEMORY.md path.
            let saved_note = "Project note: cargo test uses --locked.";
            std::fs::write(&memory_md, saved_note).expect("write MEMORY.md");

            // Spawn 2: subsequent spawn reads the persisted note into <agent-memory>.
            let mut second_req = auto_wake_test_request(&uuid::Uuid::now_v7().to_string());
            second_req.subagent_type = agent_name.to_owned();
            second_req.prompt = "Recall saved note.".to_owned();
            second_req.run_in_background = false;
            let second_res = backend.spawn(second_req, None).await.expect("second spawn");
            assert!(
                second_res.success,
                "second spawn failed: {:?}",
                second_res.error
            );

            let second_sys = server
                .conversation(2)
                .expect("second conversation recorded")
                .first_system_prompt()
                .expect("second system prompt")
                .to_owned();
            assert!(second_sys.contains("<agent-memory>"), "{second_sys}");
            assert!(
                second_sys.contains(saved_note),
                "second spawn system prompt missing saved note: {second_sys}"
            );
            assert!(
                !second_sys.contains("No MEMORY.md exists yet"),
                "second spawn must not report missing MEMORY.md"
            );

            drop(backend);
            coordinator.await.expect("coordinator");
            usage_ack.abort();
            assert_eq!(server.finish_scripts(), Vec::new());
        })
        .await;
}

/// End-to-end `run_shell_child` regression test ensuring a `memory: project` child spawned with
/// `capability_mode: ReadOnly` never receives `search_replace` or `write` tools and gets
/// read-only `<agent-memory>` guidance, whereas a `ReadWrite` child still gets edit/write tools.
#[tokio::test(flavor = "current_thread")]
async fn run_shell_child_read_only_scoped_memory_has_no_write_tools() {
    use xai_grok_agent::config::{AgentDefinition, MemoryScope};
    use xai_grok_test_support::Conversation;
    use xai_grok_tools::implementations::grok_build::task::backend::{
        ChannelBackend, SubagentBackend,
    };
    use xai_grok_tools::implementations::grok_build::task::coordinator::{
        CoordinatorConfig, SubagentCoordinator,
    };
    use xai_tool_types::SubagentCapabilityMode;

    tokio::task::LocalSet::new()
        .run_until(async {
            let workdir = tempfile::TempDir::new().expect("workdir");
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock server");
            server.set_conversations([
                Conversation::nth(1).reply("ro run done"),
                Conversation::nth(2).reply("rw run done"),
            ]);
            let (parent_cmd_tx, parent_cmd_rx) = mpsc::unbounded_channel();
            let usage_ack = tokio::task::spawn_local(acknowledge_parent_usage(parent_cmd_rx));

            let agent_name = "scoped-cap-agent";
            let mut scoped_def = AgentDefinition::general_purpose();
            scoped_def.name = agent_name.to_owned();
            scoped_def.memory = Some(MemoryScope::Project);
            scoped_def.prompt_body = Some("Inspect project state.".to_owned());

            let metas: Vec<tempfile::TempDir> = (0..2)
                .map(|_| tempfile::TempDir::new().expect("meta dir"))
                .collect();
            let contexts: Vec<SubagentSpawnContext> = metas
                .iter()
                .map(|meta| {
                    let mut ctx = ctx_with_toggle(HashMap::new());
                    configure_completion_harness(
                        &mut ctx,
                        &server,
                        RunShellChildHarnessConfig::new(
                            meta.path().to_path_buf(),
                            InitialAttemptBehavior::Normal,
                        ),
                    );
                    ctx.parent_cwd = workdir.path().to_path_buf();
                    ctx.parent_cmd_tx = Some(parent_cmd_tx.clone());
                    let mut cfg = crate::agent::config::Config::default();
                    cfg.cli_agents = vec![scoped_def.clone()];
                    ctx.agent_config = Some(cfg);
                    ctx
                })
                .collect();
            drop(parent_cmd_tx);

            let (gateway, _gateway_rx) = test_gateway_with_receiver();
            let (command_tx, command_rx) =
                SubagentCoordinator::<RunShellChildTestRunner>::channel();
            let coordinator = tokio::task::spawn_local(
                SubagentCoordinator::from_channel(
                    command_rx,
                    RunShellChildTestRunner::new(contexts, false, gateway),
                    CoordinatorConfig::default(),
                )
                .run(),
            );
            let backend = ChannelBackend::for_coordinator_session(command_tx, "setup-parent");

            let expected_dir = MemoryScope::Project
                .resolve_dir(agent_name, workdir.path())
                .path;

            // Spawn 1: ReadOnly capability override.
            let mut ro_req = auto_wake_test_request(&uuid::Uuid::now_v7().to_string());
            ro_req.subagent_type = agent_name.to_owned();
            ro_req.prompt = "Inspect read-only.".to_owned();
            ro_req.run_in_background = false;
            ro_req.runtime_overrides.capability_mode = Some(SubagentCapabilityMode::ReadOnly);
            let ro_res = backend.spawn(ro_req, None).await.expect("ro spawn");
            assert!(ro_res.success, "ro spawn failed: {:?}", ro_res.error);
            assert!(
                !expected_dir.exists(),
                "read-only scoped child must not create memory dir on disk"
            );

            let ro_conv = server.conversation(1).expect("ro conversation recorded");
            let ro_tools = ro_conv.requests()[0].offered_tool_names();
            assert!(
                ro_tools.iter().any(|name| name == "read_file"),
                "read-only child must keep read_file: {ro_tools:?}"
            );
            assert!(
                !ro_tools
                    .iter()
                    .any(|name| name == "search_replace" || name == "write"),
                "read-only child must not offer search_replace or write: {ro_tools:?}"
            );
            let ro_sys = ro_conv.first_system_prompt().expect("ro system prompt");
            assert!(ro_sys.contains("<agent-memory>"), "{ro_sys}");
            assert!(ro_sys.contains("Access: read-only"), "{ro_sys}");
            assert!(!ro_sys.contains("Create or update"), "{ro_sys}");

            // Spawn 2: ReadWrite capability override.
            let mut rw_req = auto_wake_test_request(&uuid::Uuid::now_v7().to_string());
            rw_req.subagent_type = agent_name.to_owned();
            rw_req.prompt = "Inspect read-write.".to_owned();
            rw_req.run_in_background = false;
            rw_req.runtime_overrides.capability_mode = Some(SubagentCapabilityMode::ReadWrite);
            let rw_res = backend.spawn(rw_req, None).await.expect("rw spawn");
            assert!(rw_res.success, "rw spawn failed: {:?}", rw_res.error);
            assert!(
                expected_dir.is_dir(),
                "read-write scoped child must initialize memory dir on disk"
            );

            let rw_conv = server.conversation(2).expect("rw conversation recorded");
            let rw_tools = rw_conv.requests()[0].offered_tool_names();
            assert!(
                rw_tools.iter().any(|name| name == "read_file"),
                "read-write child must offer read_file: {rw_tools:?}"
            );
            assert!(
                rw_tools.iter().any(|name| name == "search_replace"),
                "read-write child must offer search_replace: {rw_tools:?}"
            );
            assert!(
                rw_tools.iter().any(|name| name == "write"),
                "read-write child must offer write: {rw_tools:?}"
            );
            let rw_sys = rw_conv.first_system_prompt().expect("rw system prompt");
            assert!(rw_sys.contains("<agent-memory>"), "{rw_sys}");
            assert!(rw_sys.contains("Create or update"), "{rw_sys}");

            drop(backend);
            coordinator.await.expect("coordinator");
            usage_ack.abort();
            assert_eq!(server.finish_scripts(), Vec::new());
        })
        .await;
}
