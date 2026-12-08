//! Image-strip persistence policy (`acp_session_impl/image_strip.rs`).
//! Covers which `ImagesStripped` events may rewrite stored history, the deferred persist that
//! waits for the stripped retry to terminal (`Completed` or `Failed`), and the user notifications.

use std::sync::Arc;

use super::support::*;
use super::*;
use xai_grok_sampler::{InferenceLatencyStats, RequestId, SamplingEvent, StripReason};
use xai_grok_sampling_types::{ContentPart, ConversationItem, ConversationResponse};

const PERSIST_GATE_IMAGE_URI: &str = "data:image/png;base64,KEEPME";

fn user_with_image(url: &str) -> ConversationItem {
    let mut user = match ConversationItem::user("look at this") {
        ConversationItem::User(u) => u,
        _ => unreachable!(),
    };
    user.add_image(url);
    ConversationItem::User(user)
}

fn conversation_has_image(conv: &[ConversationItem], url: &str) -> bool {
    conv.iter().any(|item| match item {
        ConversationItem::User(u) => u
            .content
            .iter()
            .any(|p| matches!(p, ContentPart::Image { url: u } if u.as_ref() == url)),
        _ => false,
    })
}

async fn seed_image(actor: &SessionActor, url: &str) {
    actor
        .chat_state_handle
        .push_user_message(user_with_image(url));
    let conv = actor.chat_state_handle.get_conversation().await;
    assert!(
        conversation_has_image(&conv, url),
        "precondition: seeded image must be in chat-state"
    );
}

/// Drain the gateway channel into debug strings for notification assertions.
fn drain_gateway_debug(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<xai_acp_lib::AcpClientMessage>,
) -> String {
    let mut out = String::new();
    while let Ok(msg) = rx.try_recv() {
        out.push_str(&format!("{msg:?}\n"));
    }
    out
}

/// Several callers assert that a notification never arrives; that needs a window, not a completion signal.
/// Yield to the LocalSet for a wall-clock bound.
async fn settle() {
    let _ = tokio::time::timeout(std::time::Duration::from_millis(100), async {
        loop {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

/// Wait until the stored conversation satisfies `cond`, bounded by wall clock.
/// On timeout returns the last-read conversation so the caller's assertion fails showing the real state.
async fn wait_for_conversation(
    actor: &SessionActor,
    cond: impl Fn(&[ConversationItem]) -> bool,
) -> Vec<ConversationItem> {
    let poll = async {
        loop {
            let conv = actor.chat_state_handle.get_conversation().await;
            if cond(&conv) {
                return conv;
            }
            tokio::task::yield_now().await;
        }
    };
    match tokio::time::timeout(std::time::Duration::from_secs(5), poll).await {
        Ok(conv) => conv,
        Err(_) => actor.chat_state_handle.get_conversation().await,
    }
}

/// A session store that keeps every strip backup it is asked for.
fn backing_up_persistence() -> tokio::sync::mpsc::UnboundedSender<PersistenceMsg> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
    tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            match msg {
                PersistenceMsg::BackupChatHistoryBeforeStripAndAck { respond_to } => {
                    let _ = respond_to.send(Ok(()));
                }
                PersistenceMsg::FlushAndAck { respond_to } => {
                    let _ = respond_to.send(Ok(()));
                }
                _ => {}
            }
        }
    });
    tx
}

fn own_request(actor: &SessionActor, request_id: &RequestId) {
    own_request_built_from(actor, request_id, usize::MAX);
}

/// Owns `request_id` the way a submit does, for a request built from the first `history_len` items.
fn own_request_built_from(actor: &SessionActor, request_id: &RequestId, history_len: usize) {
    let (tx, _rx) = tokio::sync::oneshot::channel();
    actor.turn_stream_drained.lock().insert(
        request_id.clone(),
        crate::session::acp_session::StreamOwnership {
            text_only: actor.sent_route_is_text_only(None),
            history_len,
            ..crate::session::acp_session::StreamOwnership::with_waiter(Some(tx))
        },
    );
}

fn completed_event(request_id: &RequestId) -> SamplingEvent {
    SamplingEvent::Completed {
        request_id: request_id.clone(),
        response: Box::new(ConversationResponse {
            items: vec![ConversationItem::assistant("recovered")],
            stop_reason: None,
            usage: None,
            cost_usd_ticks: None,
            message_chunks_emitted: 1,
            doom_loop_signals: Vec::new(),
            stop_message: None,
            message_id: None,
            raw_stop_reason: None,
            stop_sequence: None,
            perf: None,
        }),
        metrics: InferenceLatencyStats::default(),
    }
}

fn failed_info() -> xai_grok_sampler::SamplingErrorInfo {
    xai_grok_sampler::SamplingErrorInfo {
        kind: xai_grok_sampler::SamplingErrorKind::Api,
        message: "400 Bad Request".to_string(),
        status_code: Some(400),
        is_retryable: false,
        retry_after_secs: None,
        should_retry: None,
        error_code: None,
        model_metadata: None,
        empty_response_context: None,
        doom_loop_triggers: None,
        doom_loop_aborted_at_chunk: None,
        credential: xai_grok_sampling_types::SentCredential::Unknown,
    }
}

fn images_stripped(request_id: &RequestId, urls: &[&str], reason: StripReason) -> SamplingEvent {
    SamplingEvent::ImagesStripped {
        request_id: request_id.clone(),
        stripped_urls: urls.iter().map(|u| Arc::<str>::from(*u)).collect(),
        reason,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn heuristic_images_stripped_does_not_rewrite_history() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, mut gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;
            let rid = RequestId::from("req-heuristic");
            own_request(&actor, &rid);

            actor
                .handle_sampling_event(images_stripped(
                    &rid,
                    &[PERSIST_GATE_IMAGE_URI],
                    StripReason::PayloadHeuristic,
                ))
                .await;
            actor.handle_sampling_event(completed_event(&rid)).await;
            settle().await;

            let conv = actor.chat_state_handle.get_conversation().await;
            assert!(
                conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI),
                "PayloadHeuristic must stay request-local even after Completed: {conv:?}"
            );
            let sent = drain_gateway_debug(&mut gateway_rx);
            assert!(
                sent.contains("left out of the retry"),
                "request-local strip must tell the user with the retry wording, sent: {sent}"
            );
        })
        .await;
}

/// The durable path: a server-confirmed single-image strip is buffered on `ImagesStripped` (history untouched).
/// It is persisted when the stripped retry's `Completed` proves it helped, and the user is told only then.
#[tokio::test(flavor = "current_thread")]
async fn server_rejected_strip_persists_only_after_completed() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, mut gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;
            let rid = RequestId::from("req-rejected");
            own_request(&actor, &rid);

            actor
                .handle_sampling_event(images_stripped(
                    &rid,
                    &[PERSIST_GATE_IMAGE_URI],
                    StripReason::ServerRejected,
                ))
                .await;
            let conv = actor.chat_state_handle.get_conversation().await;
            assert!(
                conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI),
                "deletion must wait for the stripped retry to succeed: {conv:?}"
            );
            assert!(
                !drain_gateway_debug(&mut gateway_rx).contains("removed from the conversation"),
                "no durable-removal note before the retry succeeds"
            );

            // A Completed for a DIFFERENT request must not consume the buffer.
            actor
                .handle_sampling_event(completed_event(&RequestId::from("req-unrelated")))
                .await;
            settle().await;
            let conv = actor.chat_state_handle.get_conversation().await;
            assert!(
                conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI),
                "a mismatched request id must leave the buffer intact: {conv:?}"
            );

            actor.handle_sampling_event(completed_event(&rid)).await;
            let conv = actor.chat_state_handle.get_conversation().await;
            assert!(
                !conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI),
                "Completed must persist the strip before the handler returns: {conv:?}"
            );
            let sent = drain_gateway_debug(&mut gateway_rx);
            assert!(
                sent.contains("removed from the conversation"),
                "persisted strip must tell the user it is permanent, sent: {sent}"
            );
        })
        .await;
}

/// A drain timeout retains request-scoped strip state across turn boundaries.
/// The late completion must still persist its own buffered strip without consuming or mutating the newer request's ownership.
#[tokio::test(flavor = "current_thread")]
async fn timed_out_strip_survives_new_turn_until_late_completed() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;

            let timed_out = RequestId::from("req-timeout-strip");
            own_request(&actor, &timed_out);
            actor
                .handle_sampling_event(images_stripped(
                    &timed_out,
                    &[PERSIST_GATE_IMAGE_URI],
                    StripReason::ServerRejected,
                ))
                .await;
            actor
                .turn_stream_drained
                .lock()
                .get_mut(&timed_out)
                .expect("timed-out request remains owned")
                .waiter
                .take();

            // The next turn keeps only timeout-owned durable work, then clears ordinary stream ownership before registering its own request
            actor.retain_timed_out_image_strips_for_new_turn();
            actor.turn_stream_drained.lock().clear();
            // A second turn boundary must not erase a strip already marked as timeout-owned while its terminal event is still in flight
            actor.retain_timed_out_image_strips_for_new_turn();
            let newer = RequestId::from("req-newer-turn");
            own_request(&actor, &newer);

            assert!(
                actor.pending_image_strip.lock().contains_key(&timed_out),
                "new-turn cleanup must retain the timed-out request's strip"
            );
            {
                let mut capture = actor.streaming_turn_capture.lock();
                capture.begin_turn(Some("newer-prompt".to_string()), 2);
                capture.start_request_stream(timed_out.as_str(), 1);
                capture.append(true, "retained partial reasoning");
            }
            actor
                .handle_sampling_event(completed_event(&timed_out))
                .await;

            let conv = wait_for_conversation(&actor, |conv| {
                !conversation_has_image(conv, PERSIST_GATE_IMAGE_URI)
            })
            .await;
            assert!(
                !conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI),
                "late Completed must persist the timed-out request's strip: {conv:?}"
            );
            assert!(
                actor.turn_stream_drained.lock().contains_key(&newer),
                "late Completed must not consume the newer request's ownership"
            );
            assert_eq!(
                actor.streaming_turn_capture.lock().reasoning_text,
                "retained partial reasoning",
                "strip-only completion must not clear capture after stream ownership was revoked"
            );
            assert!(
                actor.pending_image_strip.lock().is_empty(),
                "late Completed must consume only its request-scoped pending strip"
            );
        })
        .await;
}

/// Deliver `Completed` the way the sampler drainer does: on its own local task, so the caller can hold
/// the strip gate and observe the persist blocked on it without deadlocking the single-threaded runtime.
fn deliver_completed(
    actor: &Arc<SessionActor>,
    request_id: &RequestId,
) -> tokio::task::JoinHandle<()> {
    let actor = Arc::clone(actor);
    let request_id = request_id.clone();
    tokio::task::spawn_local(async move {
        actor
            .handle_sampling_event(completed_event(&request_id))
            .await;
    })
}

/// Rewind can commit after `Completed` arrives but before its persist acquires the strip gate.
/// The persist must acquire rewrite ownership before claiming URLs.
/// A waiting successful rewind then clears queued work while preserving the restored image and emitting no stale note.
#[tokio::test(flavor = "current_thread")]
async fn rewind_cancels_detached_image_strip_before_it_runs() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, mut gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;

            let timed_out = RequestId::from("req-rewind-detached-strip");
            own_request(&actor, &timed_out);
            actor
                .handle_sampling_event(images_stripped(
                    &timed_out,
                    &[PERSIST_GATE_IMAGE_URI],
                    StripReason::ServerRejected,
                ))
                .await;
            actor
                .turn_stream_drained
                .lock()
                .get_mut(&timed_out)
                .expect("timed-out request remains owned")
                .waiter
                .take();
            actor.retain_timed_out_image_strips_for_new_turn();
            actor.turn_stream_drained.lock().clear();

            let mut snapshot = actor
                .chat_state_handle
                .snapshot()
                .await
                .expect("snapshot available");
            snapshot.prompt_index = 2;
            snapshot.prompt_texts = vec!["image turn".into(), "later turn".into()];
            let Some(ConversationItem::User(image_turn)) = snapshot.conversation.first_mut() else {
                panic!("seeded image must be a user turn");
            };
            image_turn.prompt_index = Some(0);
            snapshot
                .conversation
                .push(ConversationItem::assistant("image answer"));
            let mut later_turn = match ConversationItem::user("later turn") {
                ConversationItem::User(user) => user,
                _ => unreachable!(),
            };
            later_turn.prompt_index = Some(1);
            snapshot
                .conversation
                .push(ConversationItem::User(later_turn));
            snapshot
                .conversation
                .push(ConversationItem::assistant("later answer"));
            actor.chat_state_handle.restore_snapshot(snapshot);
            let _ = actor.chat_state_handle.get_conversation().await;

            let strip_blocker = actor.image_strip_rewrite_barrier.lock_strip().await;
            let completed = deliver_completed(&actor, &timed_out);
            tokio::task::yield_now().await;
            assert!(
                actor
                    .pending_image_strip
                    .lock()
                    .get(&timed_out)
                    .is_some_and(|strip| !strip.applying && !strip.urls.is_empty()),
                "Completed must not claim URLs before its persist owns the gate"
            );

            let rewind_actor = Arc::clone(&actor);
            let rewind = tokio::task::spawn_local(async move {
                rewind_actor
                    .handle_rewind(RewindRequest {
                        target_prompt_index: 1,
                        force: true,
                        mode: RewindMode::ConversationOnly,
                    })
                    .await
            });
            tokio::task::yield_now().await;
            assert!(
                actor
                    .pending_image_strip
                    .lock()
                    .get(&timed_out)
                    .is_some_and(|strip| !strip.applying && !strip.urls.is_empty()),
                "rewind preflight must leave queued ownership untouched while waiting for the gate"
            );
            drop(strip_blocker);

            let rewind = rewind
                .await
                .expect("rewind task completes")
                .expect("rewind succeeds");
            assert!(rewind.success, "rewind should commit: {rewind:?}");
            completed.await.expect("Completed handler finishes");

            let conv = actor.chat_state_handle.get_conversation().await;
            assert!(
                conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI),
                "rewind invalidation must keep the restored image: {conv:?}"
            );
            assert!(actor.pending_image_strip.lock().is_empty());
            assert!(
                !drain_gateway_debug(&mut gateway_rx).contains("removed from the conversation"),
                "cancelled detached persistence must not emit a stale durable-removal note"
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn rejected_rewind_preserves_queued_image_strip() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;

            let request_id = RequestId::from("req-rejected-rewind-strip");
            own_request(&actor, &request_id);
            actor
                .handle_sampling_event(images_stripped(
                    &request_id,
                    &[PERSIST_GATE_IMAGE_URI],
                    StripReason::ServerRejected,
                ))
                .await;

            let strip_blocker = actor.image_strip_rewrite_barrier.lock_strip().await;
            let rewind_actor = Arc::clone(&actor);
            let rewind = tokio::task::spawn_local(async move {
                rewind_actor
                    .handle_rewind(RewindRequest {
                        target_prompt_index: usize::MAX,
                        force: true,
                        mode: RewindMode::ConversationOnly,
                    })
                    .await
            });
            tokio::task::yield_now().await;

            let completed = deliver_completed(&actor, &request_id);
            tokio::task::yield_now().await;
            assert!(
                actor
                    .pending_image_strip
                    .lock()
                    .get(&request_id)
                    .is_some_and(|strip| !strip.applying && !strip.urls.is_empty()),
                "rejected rewind preflight must not revoke queued strip ownership"
            );
            drop(strip_blocker);

            let rewind = rewind
                .await
                .expect("rewind task completes")
                .expect("rewind returns a response");
            assert!(
                !rewind.success,
                "invalid rewind must be rejected: {rewind:?}"
            );
            completed.await.expect("Completed handler finishes");

            let conv = actor.chat_state_handle.get_conversation().await;
            assert!(
                !conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI),
                "strip must resume after rejected rewind: {conv:?}"
            );
            assert!(actor.pending_image_strip.lock().is_empty());
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn failed_compaction_replay_preserves_queued_image_strip() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos();
            actor.session_info.id = acp::SessionId::new(format!("strip-replay-fail-{unique}"));
            let actor = Arc::new(actor);
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;

            let mut snapshot = actor
                .chat_state_handle
                .snapshot()
                .await
                .expect("snapshot available");
            snapshot.prompt_index = 2;
            snapshot.prompt_texts = vec!["image turn".into(), "later turn".into()];
            snapshot.last_compaction_prompt_index = Some(1);
            actor.chat_state_handle.restore_snapshot(snapshot);

            let session_dir = crate::session::persistence::session_dir(&actor.session_info);
            std::fs::create_dir_all(&session_dir).expect("create session dir");
            let checkpoint = crate::session::storage::SessionUpdate::Xai(Box::new(
                crate::extensions::notification::SessionNotification {
                    session_id: actor.session_info.id.clone(),
                    update: XaiSessionUpdate::CompactionCheckpoint(Box::new(
                        crate::extensions::notification::CompactionCheckpointInfo {
                            checkpoint_id: "missing".into(),
                            prompt_index_at_compaction: 1,
                            checkpoint_file: "compaction_checkpoints/missing.json".into(),
                            auto_continue: None,
                            schema_version: 1,
                            created_at: "2026-01-01T00:00:00Z".into(),
                        },
                    )),
                    meta: None,
                },
            ));
            let envelope = crate::session::storage::SessionUpdateEnvelope::from_update(&checkpoint)
                .expect("serialize checkpoint update");
            std::fs::write(
                session_dir.join("updates.jsonl"),
                format!(
                    "{}\n",
                    serde_json::to_string(&envelope).expect("serialize envelope")
                ),
            )
            .expect("write updates fixture");

            let request_id = RequestId::from("req-failed-replay-strip");
            own_request(&actor, &request_id);
            actor
                .handle_sampling_event(images_stripped(
                    &request_id,
                    &[PERSIST_GATE_IMAGE_URI],
                    StripReason::ServerRejected,
                ))
                .await;

            let strip_blocker = actor.image_strip_rewrite_barrier.lock_strip().await;
            let completed = deliver_completed(&actor, &request_id);
            tokio::task::yield_now().await;
            let rewind_actor = Arc::clone(&actor);
            let rewind = tokio::task::spawn_local(async move {
                rewind_actor
                    .handle_rewind(RewindRequest {
                        target_prompt_index: 1,
                        force: true,
                        mode: RewindMode::ConversationOnly,
                    })
                    .await
            });
            tokio::task::yield_now().await;
            assert!(
                actor
                    .pending_image_strip
                    .lock()
                    .get(&request_id)
                    .is_some_and(|strip| !strip.applying && !strip.urls.is_empty()),
                "failed replay preflight must not revoke queued strip ownership"
            );
            drop(strip_blocker);

            let rewind = rewind
                .await
                .expect("rewind task completes")
                .expect("rewind returns a response");
            assert!(!rewind.success, "missing checkpoint must reject rewind");
            completed.await.expect("Completed handler finishes");

            let conv = actor.chat_state_handle.get_conversation().await;
            let _ = std::fs::remove_dir_all(&session_dir);
            assert!(
                !conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI),
                "strip must resume after replay failure: {conv:?}"
            );
            assert!(actor.pending_image_strip.lock().is_empty());
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn pending_strip_bound_preserves_detached_and_new_url_entries() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;

            let applying_id = RequestId::from("req-applying-at-bound");
            own_request(&actor, &applying_id);
            actor
                .handle_sampling_event(images_stripped(
                    &applying_id,
                    &[PERSIST_GATE_IMAGE_URI],
                    StripReason::ServerRejected,
                ))
                .await;

            let strip_blocker = actor.image_strip_rewrite_barrier.lock_strip().await;
            let completed = deliver_completed(&actor, &applying_id);
            tokio::task::yield_now().await;
            {
                let mut pending = actor.pending_image_strip.lock();
                for index in 0..16 {
                    pending.insert(
                        RequestId::from(format!("timed-out-{index}")),
                        PendingImageStrip {
                            urls: Vec::new(),
                            timed_out: true,
                            applying: false,
                            text_only: false,
                            history_len: usize::MAX,
                        },
                    );
                }
            }
            let queued_id = RequestId::from("req-url-at-bound");
            own_request(&actor, &queued_id);
            actor
                .handle_sampling_event(images_stripped(
                    &queued_id,
                    &[PERSIST_GATE_IMAGE_URI],
                    StripReason::ServerRejected,
                ))
                .await;
            {
                let pending = actor.pending_image_strip.lock();
                assert!(
                    pending
                        .get(&applying_id)
                        .is_some_and(|strip| !strip.applying && !strip.urls.is_empty()),
                    "bound enforcement must retain detached work waiting for the rewrite gate"
                );
                assert!(
                    pending
                        .get(&queued_id)
                        .is_some_and(|strip| !strip.urls.is_empty()),
                    "bound enforcement must prioritize queued URL-bearing work over placeholders"
                );
                assert_eq!(16, pending.len());
            }
            drop(strip_blocker);
            completed.await.expect("Completed handler finishes");

            let conv = actor.chat_state_handle.get_conversation().await;
            assert!(
                !conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI),
                "retained write must finish after acquiring the gate: {conv:?}"
            );
            assert!(!actor.pending_image_strip.lock().contains_key(&applying_id));
        })
        .await;
}

/// A timeout can happen before the ordered event drainer reaches `ImagesStripped`.
/// The timeout placeholder must admit that late event and its following `Completed`, while still keeping all other late events stale.
#[tokio::test(flavor = "current_thread")]
async fn timed_out_strip_survives_when_images_stripped_is_still_queued() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;

            {
                let mut pending = actor.pending_image_strip.lock();
                for index in 0..16 {
                    pending.insert(
                        RequestId::from(format!("url-pressure-{index}")),
                        PendingImageStrip {
                            urls: vec![PERSIST_GATE_IMAGE_URI.into()],
                            timed_out: false,
                            applying: false,
                            text_only: false,
                            history_len: usize::MAX,
                        },
                    );
                }
            }
            let timed_out = RequestId::from("req-timeout-before-strip-event");
            own_request(&actor, &timed_out);
            actor.mark_stream_drain_timed_out(&timed_out);
            {
                let pending = actor.pending_image_strip.lock();
                assert_eq!(16, pending.len());
                assert!(
                    pending
                        .get(&timed_out)
                        .is_some_and(|strip| strip.timed_out && strip.urls.is_empty()),
                    "the just-timed-out placeholder must displace older URL work under pressure"
                );
            }
            actor.cancel_active_sampling_requests();
            assert!(
                actor
                    .pending_image_strip
                    .lock()
                    .get(&timed_out)
                    .is_some_and(|strip| strip.timed_out && strip.urls.is_empty()),
                "timeout must retain a placeholder before cancellation clears stream ownership"
            );

            actor
                .handle_sampling_event(images_stripped(
                    &timed_out,
                    &[PERSIST_GATE_IMAGE_URI],
                    StripReason::ServerRejected,
                ))
                .await;
            actor
                .handle_sampling_event(completed_event(&timed_out))
                .await;

            let conv = wait_for_conversation(&actor, |conv| {
                !conversation_has_image(conv, PERSIST_GATE_IMAGE_URI)
            })
            .await;
            assert!(
                !conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI),
                "queued strip and completion must resolve timeout-owned work: {conv:?}"
            );
            assert!(actor.pending_image_strip.lock().is_empty());
        })
        .await;
}

/// A strip that does not reach `Applied` must still tell the user the answer was produced without the image.
/// It just must not claim the stored conversation changed.
#[tokio::test(flavor = "current_thread")]
async fn non_applied_strip_outcome_still_notifies_the_user() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, mut gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            // Nothing seeded: the buffered URL matches no stored image, so the apply resolves as `NoMatch` rather than `Applied`
            let rid = RequestId::from("req-no-match");
            own_request(&actor, &rid);

            actor
                .handle_sampling_event(images_stripped(
                    &rid,
                    &[PERSIST_GATE_IMAGE_URI],
                    StripReason::ServerRejected,
                ))
                .await;
            actor.handle_sampling_event(completed_event(&rid)).await;
            settle().await;

            let sent = drain_gateway_debug(&mut gateway_rx);
            assert!(
                sent.contains("left out of"),
                "a non-Applied outcome must still tell the user, sent: {sent}"
            );
            assert!(
                !sent.contains("removed from the conversation"),
                "only Applied may claim the stored conversation changed, sent: {sent}"
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn server_rejected_strip_persists_when_retry_fails() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, mut gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;
            let rid = RequestId::from("req-rejected-then-fatal");
            own_request(&actor, &rid);

            actor
                .handle_sampling_event(images_stripped(
                    &rid,
                    &[PERSIST_GATE_IMAGE_URI],
                    StripReason::ServerRejected,
                ))
                .await;
            actor
                .handle_sampling_event(SamplingEvent::Failed {
                    request_id: rid.clone(),
                    error: failed_info(),
                })
                .await;
            let conv = actor.chat_state_handle.get_conversation().await;
            assert!(
                !conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI),
                "Failed after ServerRejected must persist the strip before the handler returns: {conv:?}"
            );
            let sent = drain_gateway_debug(&mut gateway_rx);
            assert!(
                sent.contains("removed from the conversation"),
                "persisted Failed strip must tell the user it is permanent, sent: {sent}"
            );

            actor.handle_sampling_event(completed_event(&rid)).await;
            settle().await;
            let conv = actor.chat_state_handle.get_conversation().await;
            assert!(
                !conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI),
                "a later Completed must not restore the stripped image: {conv:?}"
            );
        })
        .await;
}

/// Blame is judged on unique URLs: two DISTINCT stripped images are ambiguous and stay request-local.
/// The same image stored twice is one suspect and persists (both occurrences).
#[tokio::test(flavor = "current_thread")]
async fn multi_image_blame_is_judged_on_unique_urls() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            let second_uri = "data:image/png;base64,c2Vjb25kLWltYWdl";
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;
            seed_image(&actor, second_uri).await;

            // Two distinct URLs: ambiguous, never persists.
            let rid = RequestId::from("req-ambiguous");
            own_request(&actor, &rid);
            actor
                .handle_sampling_event(images_stripped(
                    &rid,
                    &[PERSIST_GATE_IMAGE_URI, second_uri],
                    StripReason::ServerRejected,
                ))
                .await;
            actor.handle_sampling_event(completed_event(&rid)).await;
            settle().await;
            let conv = actor.chat_state_handle.get_conversation().await;
            assert!(
                conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI)
                    && conversation_has_image(&conv, second_uri),
                "ambiguous blame must not delete stored images: {conv:?}"
            );

            // The same URL twice (attached in two turns): one suspect, persists, removing both stored occurrences
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;
            let rid = RequestId::from("req-duplicate");
            own_request(&actor, &rid);
            actor
                .handle_sampling_event(images_stripped(
                    &rid,
                    &[PERSIST_GATE_IMAGE_URI, PERSIST_GATE_IMAGE_URI],
                    StripReason::ServerRejected,
                ))
                .await;
            actor.handle_sampling_event(completed_event(&rid)).await;
            let conv = wait_for_conversation(&actor, |conv| {
                !conversation_has_image(conv, PERSIST_GATE_IMAGE_URI)
            })
            .await;
            assert!(
                !conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI),
                "a single unique URL is unambiguous blame: {conv:?}"
            );
            assert!(
                conversation_has_image(&conv, second_uri),
                "the unrelated image must survive: {conv:?}"
            );
        })
        .await;
}

const TEST_BASE_URL: &str = "http://localhost";

/// Switches the actor to a catalog row with this image support; `None` switches to a model with no catalog row.
async fn select_model_images(actor: &SessionActor, supports_images: Option<bool>) {
    let id = match supports_images {
        Some(true) => "vision-model",
        Some(false) => "text-only-model",
        None => "uncatalogued-model",
    };
    if let Some(supports) = supports_images {
        add_catalog_row(actor, id, supports, TEST_BASE_URL);
    }
    switch_route(actor, id, TEST_BASE_URL).await;
}

/// Catalog image support, strip reason, stripped URLs, expected verdict.
type DeferCase<'a> = (Option<bool>, StripReason, &'a [Arc<str>], bool);

/// Text-only verdicts name the model, so every stripped image is to blame; vision or unknown keeps the URL rule.
#[tokio::test(flavor = "current_thread")]
async fn should_defer_image_strip_table() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
            let one: Vec<Arc<str>> = vec![Arc::from("data:image/png;base64,AAAA")];
            let two: Vec<Arc<str>> = vec![
                Arc::from("data:image/png;base64,AAAA"),
                Arc::from("data:image/png;base64,BBBB"),
            ];
            let cases: [DeferCase<'_>; 18] = [
                (Some(false), StripReason::PayloadHeuristic, &[], false),
                (Some(false), StripReason::PayloadHeuristic, &one, true),
                (Some(false), StripReason::PayloadHeuristic, &two, true),
                (Some(false), StripReason::ServerRejected, &[], false),
                (Some(false), StripReason::ServerRejected, &one, true),
                (Some(false), StripReason::ServerRejected, &two, true),
                (None, StripReason::PayloadHeuristic, &[], false),
                (None, StripReason::PayloadHeuristic, &one, false),
                (None, StripReason::PayloadHeuristic, &two, false),
                (None, StripReason::ServerRejected, &[], false),
                (None, StripReason::ServerRejected, &one, true),
                (None, StripReason::ServerRejected, &two, false),
                (Some(true), StripReason::PayloadHeuristic, &[], false),
                (Some(true), StripReason::PayloadHeuristic, &one, false),
                (Some(true), StripReason::PayloadHeuristic, &two, false),
                (Some(true), StripReason::ServerRejected, &[], false),
                (Some(true), StripReason::ServerRejected, &one, true),
                (Some(true), StripReason::ServerRejected, &two, false),
            ];
            for (supports_images, reason, urls, expected) in cases {
                select_model_images(&actor, supports_images).await;
                actor.prepare_sampler_for_turn().await;
                assert_eq!(
                    SessionActor::should_defer_image_strip(
                        actor.sent_route_is_text_only(None),
                        urls,
                        &reason
                    ),
                    expected,
                    "supports_images={supports_images:?} reason={reason:?} urls={}",
                    urls.len()
                );
            }
        })
        .await;
}

async fn assert_text_only_heuristic_strip_persists(urls: &[&str]) {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, mut gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            select_model_images(&actor, Some(false)).await;
            for url in urls {
                seed_image(&actor, url).await;
            }
            let rid = RequestId::from("req-text-only");
            submit_request(&actor, &rid).await;
            actor
                .handle_sampling_event(images_stripped(&rid, urls, StripReason::PayloadHeuristic))
                .await;
            assert!(
                !drain_gateway_debug(&mut gateway_rx).contains("left out of the retry"),
                "a text-only strip is not request-local"
            );
            actor.handle_sampling_event(completed_event(&rid)).await;
            let conv = actor.chat_state_handle.get_conversation().await;
            for url in urls {
                assert!(
                    !conversation_has_image(&conv, url),
                    "Completed must persist a text-only strip: {conv:?}"
                );
            }
            let sent = drain_gateway_debug(&mut gateway_rx);
            assert!(
                sent.contains(&format!(
                    "The current model does not take images, so {} image(s) were removed",
                    urls.len()
                )),
                "the note must say why, sent: {sent}"
            );
            assert!(
                sent.contains("switching to a model that takes images"),
                "the note must say how to get them back, sent: {sent}"
            );
        })
        .await;
}

/// The mlx-node engine's uncoded 400 reads as a heuristic strip; on a text-only model it must still leave history.
#[tokio::test(flavor = "current_thread")]
async fn text_only_model_persists_multi_image_heuristic_strip() {
    assert_text_only_heuristic_strip_persists(&[
        PERSIST_GATE_IMAGE_URI,
        "data:image/png;base64,c2Vjb25kLWltYWdl",
    ])
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn text_only_model_persists_single_image_heuristic_strip() {
    assert_text_only_heuristic_strip_persists(&[PERSIST_GATE_IMAGE_URI]).await;
}

const SECOND_IMAGE_URI: &str = "data:image/png;base64,c2Vjb25kLWltYWdl";

/// Pushes the sampler config for the model selected now, then owns `rid` the way a submit does.
async fn submit_request(actor: &SessionActor, rid: &RequestId) {
    let history_len = actor.chat_state_handle.get_conversation_len().await;
    actor.prepare_sampler_for_turn().await;
    own_request_built_from(actor, rid, history_len);
}

/// The request went to a vision model; a switch to a text-only model while it is in flight must not turn its
/// heuristic strip into a history rewrite.
#[tokio::test(flavor = "current_thread")]
async fn model_switch_mid_request_to_text_only_keeps_strip_request_local() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, mut gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;
            seed_image(&actor, SECOND_IMAGE_URI).await;
            select_model_images(&actor, Some(true)).await;
            let rid = RequestId::from("req-vision-then-switch");
            submit_request(&actor, &rid).await;
            select_model_images(&actor, Some(false)).await;

            actor
                .handle_sampling_event(images_stripped(
                    &rid,
                    &[PERSIST_GATE_IMAGE_URI, SECOND_IMAGE_URI],
                    StripReason::PayloadHeuristic,
                ))
                .await;
            actor.handle_sampling_event(completed_event(&rid)).await;
            settle().await;

            let conv = actor.chat_state_handle.get_conversation().await;
            assert!(
                conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI)
                    && conversation_has_image(&conv, SECOND_IMAGE_URI),
                "a strip on a vision request must not rewrite history after a switch: {conv:?}"
            );
            let sent = drain_gateway_debug(&mut gateway_rx);
            assert!(
                sent.contains("left out of the retry"),
                "the strip stays request-local, sent: {sent}"
            );
            assert!(
                !sent.contains("does not take images"),
                "the vision request must not be blamed on the new model, sent: {sent}"
            );
        })
        .await;
}

/// The request went to a text-only model; a switch to a vision model while it is in flight must not leave its
/// images in history for the next request to resend.
#[tokio::test(flavor = "current_thread")]
async fn model_switch_mid_request_to_vision_still_persists_text_only_strip() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, mut gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;
            seed_image(&actor, SECOND_IMAGE_URI).await;
            select_model_images(&actor, Some(false)).await;
            let rid = RequestId::from("req-text-only-then-switch");
            submit_request(&actor, &rid).await;
            select_model_images(&actor, Some(true)).await;

            actor
                .handle_sampling_event(images_stripped(
                    &rid,
                    &[PERSIST_GATE_IMAGE_URI, SECOND_IMAGE_URI],
                    StripReason::PayloadHeuristic,
                ))
                .await;
            actor.handle_sampling_event(completed_event(&rid)).await;

            let conv = wait_for_conversation(&actor, |conv| {
                !conversation_has_image(conv, PERSIST_GATE_IMAGE_URI)
                    && !conversation_has_image(conv, SECOND_IMAGE_URI)
            })
            .await;
            assert!(
                !conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI)
                    && !conversation_has_image(&conv, SECOND_IMAGE_URI),
                "a text-only request's strip must persist after a switch: {conv:?}"
            );
            let sent = drain_gateway_debug(&mut gateway_rx);
            assert!(
                !sent.contains("left out of the retry"),
                "the strip is not request-local, sent: {sent}"
            );
            assert!(
                sent.contains("does not take images, so 2 image(s) were removed"),
                "the note names the request's model, sent: {sent}"
            );
        })
        .await;
}

/// A drain timeout and a turn boundary leave only a placeholder; it must keep the request's model verdict so a
/// late strip after a switch is still admitted and persisted.
#[tokio::test(flavor = "current_thread")]
async fn model_switch_after_drain_timeout_keeps_text_only_strip_admitted() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;
            seed_image(&actor, SECOND_IMAGE_URI).await;
            select_model_images(&actor, Some(false)).await;
            let rid = RequestId::from("req-text-only-timed-out");
            submit_request(&actor, &rid).await;
            actor.mark_stream_drain_timed_out(&rid);
            actor.retain_timed_out_image_strips_for_new_turn();
            actor.turn_stream_drained.lock().clear();
            select_model_images(&actor, Some(true)).await;

            actor
                .handle_sampling_event(images_stripped(
                    &rid,
                    &[PERSIST_GATE_IMAGE_URI, SECOND_IMAGE_URI],
                    StripReason::PayloadHeuristic,
                ))
                .await;
            actor.handle_sampling_event(completed_event(&rid)).await;

            let conv = wait_for_conversation(&actor, |conv| {
                !conversation_has_image(conv, PERSIST_GATE_IMAGE_URI)
                    && !conversation_has_image(conv, SECOND_IMAGE_URI)
            })
            .await;
            assert!(
                !conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI)
                    && !conversation_has_image(&conv, SECOND_IMAGE_URI),
                "the placeholder must admit the late text-only strip: {conv:?}"
            );
            assert!(actor.pending_image_strip.lock().is_empty());
        })
        .await;
}

/// Every gateway message as debug text; the ones that wait for an ack are answered so a real turn never blocks.
fn collect_gateway(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<xai_acp_lib::AcpClientMessage>,
) -> Arc<parking_lot::Mutex<String>> {
    let seen = Arc::new(parking_lot::Mutex::new(String::new()));
    let sink = Arc::clone(&seen);
    tokio::task::spawn_local(async move {
        while let Some(msg) = rx.recv().await {
            sink.lock().push_str(&format!("{msg:?}\n"));
            if let xai_acp_lib::AcpClientMessage::SessionNotification(args) = msg {
                let _ = args.response_tx.send(Ok(()));
            }
        }
    });
    seen
}

/// A session whose sampler talks to `server`, with the production event drainer.
async fn actor_on_mock_server(
    server: &xai_grok_test_support::MockInferenceServer,
) -> (Arc<SessionActor>, Arc<parking_lot::Mutex<String>>) {
    let (event_tx, mut event_rx) =
        tokio::sync::mpsc::unbounded_channel::<xai_grok_sampler::SamplingEvent>();
    let sampler = xai_grok_sampler::SamplerActor::spawn(
        xai_grok_sampler::SamplerConfig {
            base_url: server.url(),
            model: "test".to_string(),
            api_backend: xai_grok_sampler::ApiBackend::Responses,
            context_window: 256_000,
            max_retries: Some(5),
            idle_timeout_secs: Some(30),
            ..Default::default()
        },
        xai_grok_sampler::RetryPolicy {
            max_retries: 5,
            ..Default::default()
        },
        event_tx,
    );
    let (gateway_tx, gateway_rx) = tokio::sync::mpsc::unbounded_channel();
    let seen = collect_gateway(gateway_rx);
    let persistence_tx = backing_up_persistence();
    let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
    actor.sampler_handle = sampler;
    actor.max_retries = 5;
    let actor = Arc::new(actor);
    let drainer = Arc::clone(&actor);
    tokio::task::spawn_local(async move {
        while let Some(event) = event_rx.recv().await {
            drainer.handle_sampling_event(event).await;
        }
    });
    (actor, seen)
}

fn add_catalog_row(actor: &SessionActor, id: &str, supports_images: bool, base_url: &str) {
    let entry = crate::agent::config::ModelEntry::from_config_entry(
        &crate::agent::config::ModelEntryConfig {
            model: id.into(),
            base_url: base_url.into(),
            context_window: std::num::NonZeroU64::new(200_000).unwrap(),
            supports_images: Some(supports_images),
            ..Default::default()
        },
    );
    actor.models_manager.insert_test_entry(id, entry);
}

/// What a model switch changes for routing: the selected catalog key and the session's sampling config.
async fn switch_route(actor: &SessionActor, id: &str, base_url: &str) {
    actor
        .selected_model_key
        .replace(Some(acp::ModelId::new(id)));
    let mut cfg = actor
        .chat_state_handle
        .get_sampling_config()
        .await
        .expect("test actor has sampling config");
    cfg.model = id.to_string();
    cfg.base_url = base_url.to_string();
    cfg.api_backend = xai_grok_sampling_types::ApiBackend::Responses;
    actor.chat_state_handle.update_sampling_config(cfg);
}

/// The request keeps the model it was built with; a switch to a text-only model before the config push must not
/// make the vision request's 413 strip a history rewrite.
#[tokio::test(flavor = "current_thread")]
async fn switch_after_request_build_judges_the_strip_by_the_model_sent() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = xai_grok_test_support::MockInferenceServer::start()
                .await
                .expect("mock inference server");
            server.enqueue_response(
                "/v1/responses",
                xai_grok_test_support::ScriptedResponse::text(413, "request entity too large"),
            );
            let (actor, seen) = actor_on_mock_server(&server).await;
            add_catalog_row(&actor, "vision-model", true, &server.url());
            add_catalog_row(&actor, "text-only-model", false, &server.url());
            switch_route(&actor, "vision-model", &server.url()).await;
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;
            let history_len = actor.chat_state_handle.get_conversation_len().await;
            let request = actor
                .chat_state_handle
                .build_request(
                    Vec::new(),
                    None,
                    actor.session_id_string(),
                    "req-built-for-vision".to_string(),
                )
                .await
                .expect("chat state actor should be alive");
            switch_route(&actor, "text-only-model", &server.url()).await;

            let mut budget = actor.rate_limit_wait_budget(None);
            actor
                .run_turn_via_sampler(
                    request,
                    history_len,
                    &mut budget,
                    transient_state(0, false),
                    false,
                    TurnParkState::Fresh,
                )
                .await
                .expect("the stripped retry succeeds");

            let sent: Vec<String> = server
                .requests()
                .into_iter()
                .filter(|r| r.path == "/v1/responses")
                .map(|r| {
                    r.body
                        .as_ref()
                        .and_then(|b| b.get("model"))
                        .and_then(|m| m.as_str())
                        .unwrap_or_default()
                        .to_string()
                })
                .collect();
            assert_eq!(
                sent.first().map(String::as_str),
                Some("vision-model"),
                "the request goes to the model it was built for: {sent:?}"
            );
            let conv = actor.chat_state_handle.get_conversation().await;
            assert!(
                conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI),
                "a strip of a request sent to a vision model stays request-local: {conv:?}"
            );
            let notes = seen.lock().clone();
            assert!(
                notes.contains("left out of the retry"),
                "the user hears the request-local note, sent: {notes}"
            );
        })
        .await;
}

/// A strip whose backup cannot be written must leave the live history alone, so a later ordinary rewrite cannot
/// save the loss without a backup.
#[tokio::test(flavor = "current_thread")]
async fn failed_strip_backup_keeps_images_in_live_and_rewritten_history() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, mut gateway_rx) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let (persistence_tx, mut persistence_rx) =
                tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
            let rewrites = Arc::new(parking_lot::Mutex::new(Vec::<Vec<ConversationItem>>::new()));
            let sink = Arc::clone(&rewrites);
            // Every ack this store owes for a strip is a failure: the backup cannot be written
            tokio::task::spawn_local(async move {
                while let Some(msg) = persistence_rx.recv().await {
                    match msg {
                        PersistenceMsg::BackupChatHistoryBeforeStripAndAck { respond_to }
                        | PersistenceMsg::ReplaceChatHistoryForStripAndAck { respond_to, .. } => {
                            let _ = respond_to.send(Err(std::io::Error::other("backup failed")));
                        }
                        PersistenceMsg::ReplaceChatHistory(items) => sink.lock().push(items),
                        PersistenceMsg::FlushAndAck { respond_to } => {
                            let _ = respond_to.send(Ok(()));
                        }
                        _ => {}
                    }
                }
            });
            let (actor, _events) = create_test_actor_with_chat_persistence(
                0,
                256_000,
                85,
                gateway_tx,
                persistence_tx.clone(),
                Box::new(
                    crate::session::chat_persistence::ChannelChatPersistence::new(persistence_tx),
                ),
            )
            .await;
            let actor = Arc::new(actor);
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;
            seed_image(&actor, SECOND_IMAGE_URI).await;
            select_model_images(&actor, Some(false)).await;
            let rid = RequestId::from("req-backup-fails");
            submit_request(&actor, &rid).await;
            actor
                .handle_sampling_event(images_stripped(
                    &rid,
                    &[PERSIST_GATE_IMAGE_URI, SECOND_IMAGE_URI],
                    StripReason::PayloadHeuristic,
                ))
                .await;
            actor.handle_sampling_event(completed_event(&rid)).await;

            let conv = actor.chat_state_handle.get_conversation().await;
            assert!(
                conversation_has_image(&conv, PERSIST_GATE_IMAGE_URI)
                    && conversation_has_image(&conv, SECOND_IMAGE_URI),
                "a strip that could not be backed up must leave the live history alone: {conv:?}"
            );
            let sent = drain_gateway_debug(&mut gateway_rx);
            assert!(
                sent.contains("left out of this request"),
                "the user hears the images were only left out of this request, sent: {sent}"
            );

            actor.chat_state_handle.replace_conversation(conv);
            let rewritten = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let Some(items) = rewrites.lock().last().cloned() {
                        return items;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the rewrite reaches the store");
            assert!(
                conversation_has_image(&rewritten, PERSIST_GATE_IMAGE_URI)
                    && conversation_has_image(&rewritten, SECOND_IMAGE_URI),
                "a later rewrite must save the images: {rewritten:?}"
            );
        })
        .await;
}

fn image_count(conv: &[ConversationItem], url: &str) -> usize {
    conv.iter()
        .map(|item| match item {
            ConversationItem::User(u) => u
                .content
                .iter()
                .filter(|p| matches!(p, ContentPart::Image { url: u } if u.as_ref() == url))
                .count(),
            _ => 0,
        })
        .sum()
}

/// A text-only request whose terminal event comes late must not strip a same-image attachment made after it was sent.
#[tokio::test(flavor = "current_thread")]
async fn late_text_only_strip_keeps_a_newer_attachment_of_the_same_image() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (gateway_tx, _) =
                tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
            let persistence_tx = backing_up_persistence();
            let actor =
                Arc::new(create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await);
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;
            select_model_images(&actor, Some(false)).await;
            let rid = RequestId::from("req-text-only-late");
            submit_request(&actor, &rid).await;
            actor.mark_stream_drain_timed_out(&rid);
            actor.retain_timed_out_image_strips_for_new_turn();
            actor.turn_stream_drained.lock().clear();

            select_model_images(&actor, Some(true)).await;
            seed_image(&actor, PERSIST_GATE_IMAGE_URI).await;
            assert_eq!(
                image_count(
                    &actor.chat_state_handle.get_conversation().await,
                    PERSIST_GATE_IMAGE_URI
                ),
                2
            );

            actor
                .handle_sampling_event(images_stripped(
                    &rid,
                    &[PERSIST_GATE_IMAGE_URI],
                    StripReason::PayloadHeuristic,
                ))
                .await;
            actor.handle_sampling_event(completed_event(&rid)).await;

            let conv = actor.chat_state_handle.get_conversation().await;
            assert_eq!(
                image_count(&conv, PERSIST_GATE_IMAGE_URI),
                1,
                "only the occurrence the late request held is removed: {conv:?}"
            );
            assert!(
                conversation_has_image(&conv[conv.len() - 1..], PERSIST_GATE_IMAGE_URI),
                "the newer attachment keeps its image: {conv:?}"
            );
        })
        .await;
}
