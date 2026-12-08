//! These tests run the real turn loop against a mock server that 401s requests without the bearer it accepts.
//! A static api key cannot be refreshed, so a 401 on a model with no auth provider ends the turn.

use super::support::*;
use super::*;
use std::sync::Arc;
use std::time::Duration;
use xai_grok_test_support::{MockInferenceServer, MockModelEntry, ScriptedResponse};

/// `x.ai/session_notification` payloads the client was sent.
type XaiUpdates = Arc<parking_lot::Mutex<Vec<serde_json::Value>>>;

fn drain_gateway(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<xai_acp_lib::AcpClientMessage>,
) -> XaiUpdates {
    let captured = XaiUpdates::default();
    let sink = captured.clone();
    tokio::task::spawn_local(async move {
        while let Some(msg) = rx.recv().await {
            match msg {
                xai_acp_lib::AcpClientMessage::SessionNotification(args) => {
                    let _ = args.response_tx.send(Ok(()));
                }
                xai_acp_lib::AcpClientMessage::ExtNotification(args) => {
                    if let Ok(value) = serde_json::from_str(args.params.get()) {
                        sink.lock().push(value);
                    }
                }
                _ => {}
            }
        }
    });
    captured
}

/// `(error_type, message)` of the turn's terminal `retryState`, if the client was told about one.
fn terminal_failure(updates: &XaiUpdates) -> Option<(String, String)> {
    updates.lock().iter().find_map(|value| {
        let update = value.get("update")?;
        if update.get("sessionUpdate")? != "retry_state" || update.get("type")? != "failed" {
            return None;
        }
        Some((
            update.get("error_type")?.as_str()?.to_owned(),
            update.get("message")?.as_str()?.to_owned(),
        ))
    })
}

/// `(attempt, max_retries, reason)` of every `retryState` Retrying update the
/// client was sent, in order.
fn retrying_updates(updates: &XaiUpdates) -> Vec<(u32, u32, String)> {
    updates
        .lock()
        .iter()
        .filter_map(|value| {
            let update = value.get("update")?;
            if update.get("sessionUpdate")? != "retry_state" || update.get("type")? != "retrying" {
                return None;
            }
            Some((
                update.get("attempt")?.as_u64()? as u32,
                update.get("max_retries")?.as_u64()? as u32,
                update.get("reason")?.as_str()?.to_owned(),
            ))
        })
        .collect()
}

fn drain_persistence(mut rx: tokio::sync::mpsc::UnboundedReceiver<PersistenceMsg>) {
    tokio::task::spawn_local(async move {
        while let Some(msg) = rx.recv().await {
            if let PersistenceMsg::FlushAndAck { respond_to } = msg {
                let _ = respond_to.send(Ok(()));
            }
        }
    });
}

/// Shape options for [`loopback_actor`].
#[derive(Default)]
struct ActorShape {
    /// Shape the actor like a spawned subagent turn — the only shape that
    /// gets a 429 wait budget.
    is_subagent: bool,
    /// Budgeted workflow child (`task_output_token_budget` grant) — excluded from the park.
    task_output_budget: Option<u64>,
    /// `[auth_provider.*]` behind the model; `None` is a plain api-key model.
    provider: Option<xai_grok_login::AuthProviderRef>,
}

/// Actor on the `xai.api_key` method against the mock server, with a real sampler and no key in chat state.
/// The model's auth facts are seeded, so no config file is read.
async fn loopback_actor(
    server: &MockInferenceServer,
    shape: ActorShape,
) -> (Arc<SessionActor>, XaiUpdates) {
    let sampling_cfg = xai_grok_sampler::SamplerConfig {
        base_url: server.url(),
        model: "test".to_string(),
        api_backend: xai_grok_sampler::ApiBackend::Responses,
        context_window: 256_000,
        max_retries: Some(0),
        idle_timeout_secs: Some(30),
        ..Default::default()
    };
    let (sampler_event_tx, sampler_event_rx) =
        tokio::sync::mpsc::unbounded_channel::<xai_grok_sampler::SamplingEvent>();
    let sampler_handle = xai_grok_sampler::SamplerActor::spawn(
        sampling_cfg,
        xai_grok_sampler::RetryPolicy {
            max_retries: 0,
            ..Default::default()
        },
        sampler_event_tx,
    );

    let (gateway_tx, gateway_rx) = tokio::sync::mpsc::unbounded_channel();
    let xai_updates = drain_gateway(gateway_rx);
    let (persistence_tx, persistence_rx) = tokio::sync::mpsc::unbounded_channel();
    drain_persistence(persistence_rx);

    let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
    actor.sampler_handle = sampler_handle;
    actor.auth_method_id = test_auth_method_id("xai.api_key");
    if shape.is_subagent {
        let mut hints = actor.startup_hints.clone();
        hints.is_subagent = true;
        actor.startup_hints = hints;
    }
    if let Some(grant) = shape.task_output_budget {
        actor.tool_context.task_output_token_budget = Some(
            crate::tools::tool_context::TaskOutputTokenBudget::limited(grant),
        );
    }

    let mut cfg = actor
        .chat_state_handle
        .get_sampling_config()
        .await
        .expect("test actor has sampling config");
    cfg.base_url = server.url();
    cfg.api_backend = xai_grok_sampling_types::ApiBackend::Responses;
    cfg.model = "test".to_string();
    actor.chat_state_handle.update_sampling_config(cfg);
    let mut creds = actor.chat_state_handle.get_credentials().await;
    creds.api_key = None;
    creds.auth_type = xai_chat_state::AuthType::ApiKey;
    actor.chat_state_handle.update_credentials(creds);

    actor
        .model_auth_memo
        .replace(Some(crate::session::acp_session::ModelAuthMemo {
            model_id: "test".to_string(),
            model_key: None,
            facts: crate::agent::config::ModelAuthFacts {
                byok: if shape.provider.is_some() {
                    crate::agent::auth_method::ModelByok::Byok
                } else {
                    crate::agent::auth_method::ModelByok::NotByok
                },
                auth_scheme: Default::default(),
            },
            provider: shape.provider,
            stored_key: None,
        }));

    actor
        .workspace_ops
        .bind_local_session(
            &actor.session_id_string(),
            actor.tool_context.cwd.as_path().to_path_buf(),
            actor.tool_context.hunk_tracker_handle.clone(),
            actor.agent.borrow().tool_bridge().toolset(),
            None,
        )
        .expect("bind_local_session");

    let actor = Arc::new(actor);
    {
        let drainer = actor.clone();
        let mut sampler_event_rx = sampler_event_rx;
        tokio::task::spawn_local(async move {
            while let Some(event) = sampler_event_rx.recv().await {
                drainer.handle_sampling_event(event).await;
            }
        });
    }
    (actor, xai_updates)
}

/// One prompt turn under a virtual-time cap: under `start_paused` virtual spend scales with host
/// load, so caps are anti-hang bounds only and never assert timing.
async fn run_prompt_with_cap(
    actor: &Arc<SessionActor>,
    prompt_id: &str,
    cap_secs: u64,
) -> Result<crate::session::commands::PromptTurnOk, acp::Error> {
    let prompt_blocks = vec![acp::ContentBlock::Text(acp::TextContent::new(
        "hello".to_string(),
    ))];
    tokio::time::timeout(
        Duration::from_secs(cap_secs),
        actor.handle_prompt(
            prompt_id,
            prompt_blocks,
            PromptMode::Agent,
            None,
            None,
            true,
            /* send_now */ false,
            None,
            None,
            None,
        ),
    )
    .await
    .expect("turn must finish within timeout")
}

/// The turn future needs a session-sized stack (spawn.rs: 8 MiB); default test stacks overflow.
fn on_session_stack(test: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(test)
        .expect("spawn test thread")
        .join()
        .expect("test thread panicked");
}

fn run_current_thread<F: std::future::Future>(paused: bool, fut: impl FnOnce() -> F) {
    let mut builder = tokio::runtime::Builder::new_current_thread();
    builder.enable_all();
    if paused {
        builder.start_paused(true);
    }
    let rt = builder.build().expect("test runtime");
    let local = tokio::task::LocalSet::new();
    rt.block_on(local.run_until(async move {
        fut().await;
    }));
}

/// A 401 for a request that went out with no credential ends the turn on the first send: no
/// resubmit, no `Retrying` update, one terminal `retryState` the client can key a sign-in on.
#[test]
fn credential_less_401_fails_the_turn_on_the_first_send() {
    on_session_stack(|| {
        run_current_thread(true, || async {
            let server = MockInferenceServer::start_with_required_auth(
                vec![MockModelEntry::new("test")],
                "never-issued-token",
            )
            .await
            .expect("mock inference server");
            let (actor, updates) = loopback_actor(&server, ActorShape::default()).await;

            let outcome = run_prompt_with_cap(&actor, "credential-less-401", 86_400).await;
            let err = outcome.expect_err("a credential-less 401 must fail the turn");
            let rendered = serde_json::to_string(&err.data).unwrap_or_default();
            assert!(
                rendered.contains("Unauthorized (401)"),
                "the turn error must carry the 401: {rendered}"
            );

            let inference: Vec<_> = server
                .requests()
                .into_iter()
                .filter(|r| r.path.contains("/responses"))
                .collect();
            assert_eq!(inference.len(), 1, "no resubmit after the 401");
            assert_eq!(
                inference[0].authorization, None,
                "the send carried no credential"
            );
            assert_eq!(retrying_updates(&updates), vec![]);
            let (error_type, message) =
                terminal_failure(&updates).expect("the client must get a terminal retryState");
            assert_eq!(error_type, "auth", "{message}");
            assert!(message.contains("Unauthorized (401)"), "{message}");
        });
    });
}

/// Rule: budgeted workflow children are excluded from the park — the output-budget gate
/// fails the turn closed before the auth arms run.
#[test]
fn budgeted_workflow_child_credential_less_401_stays_terminal() {
    on_session_stack(|| {
        run_current_thread(true, || async {
            let server = MockInferenceServer::start_with_required_auth(
                vec![MockModelEntry::new("test")],
                "never-issued-token",
            )
            .await
            .expect("mock inference server");

            let (actor, _updates) = loopback_actor(
                &server,
                ActorShape {
                    task_output_budget: Some(100_000),
                    ..Default::default()
                },
            )
            .await;

            let outcome = run_prompt_with_cap(&actor, "budgeted-child-terminal", 86_400).await;
            let err = outcome.expect_err("a budgeted child's credential-less 401 must be terminal");
            let rendered = serde_json::to_string(&err.data).unwrap_or_default();
            assert!(
                rendered.contains("budgeted workflow child model request failed"),
                "failure must classify via the output-budget gate, got: {rendered}"
            );

            let inference: Vec<_> = server
                .requests()
                .into_iter()
                .filter(|r| r.path.contains("/responses"))
                .collect();
            assert_eq!(
                inference.len(),
                1,
                "budgeted children fail on the first 401: no parked resubmits"
            );
        });
    });
}

/// Rule: a parked resubmit's 429 waits never re-prepare — the mid-wait re-prepare is park-gated,
/// else each wait re-mints the provider token. Subagent-shaped: only subagent turns get a wait budget.
/// Real clock: the mint runs a helper process, which a paused clock would time out.
#[tokio::test(flavor = "current_thread")]
async fn parked_429_wait_does_not_re_mint_the_provider_token() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start_with_models(vec![MockModelEntry::new("test")])
                .await
                .expect("mock inference server");
            // One 429 rung, then the default 200: exactly one paced wait of about a second.
            let mut rate_limited =
                ScriptedResponse::json(429, serde_json::json!({ "error": "rate limited" }));
            rate_limited
                .headers
                .push(("retry-after".to_owned(), "1".to_owned()));
            server.enqueue_response("/v1/responses", rate_limited);

            let dir = tempfile::tempdir().expect("tempdir");
            let mint_count = || {
                std::fs::read_to_string(dir.path().join("count"))
                    .expect("mint count")
                    .lines()
                    .count()
            };
            let mut provider =
                xai_grok_login::test_counting_provider("parked-429-no-remint", dir.path());
            // Inside the expiry skew: every pre-turn refresh re-mints, so a re-prepare shows in the count.
            provider.config.token_ttl_secs = Some(1);
            let token = provider
                .ensure_fresh_token(None)
                .await
                .rotated()
                .expect("first mint");
            assert_eq!(mint_count(), 1);
            let (actor, _updates) = loopback_actor(
                &server,
                ActorShape {
                    is_subagent: true,
                    provider: Some(provider),
                    ..Default::default()
                },
            )
            .await;
            let mut creds = actor.chat_state_handle.get_credentials().await;
            creds.api_key = Some(token);
            actor.chat_state_handle.update_credentials(creds);

            let request = super::rate_limit_backoff_tests::conversation_request(&actor).await;
            let mut budget = actor.rate_limit_wait_budget(None);
            let outcome = tokio::time::timeout(
                Duration::from_secs(300),
                actor.run_turn_via_sampler(
                    request,
                    usize::MAX,
                    &mut budget,
                    transient_state(0, true),
                    false,
                    TurnParkState::Parked,
                ),
            )
            .await
            .expect("turn must finish within timeout");
            assert!(
                matches!(outcome, Ok(SamplerTurnOutcome::Response(..))),
                "the parked resubmit must recover after the paced wait"
            );
            assert_eq!(budget.attempts_used(), 1, "the pacer must own the 429 wait");
            assert_eq!(
                mint_count(),
                1,
                "a parked iteration's 429 wait must not re-mint"
            );
        })
        .await;
}
