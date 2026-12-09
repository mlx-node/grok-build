//! A request whose model and base URL the catalog marks text-only carries no image; saved history keeps every image.

use std::sync::Arc;

use super::support::*;
use super::*;
use xai_grok_sampler::IMAGE_OMITTED_NO_VISION;
use xai_grok_sampling_types::conversation::{AssistantItem, ToolCall};
use xai_grok_sampling_types::{ContentPart, ConversationItem};
use xai_grok_test_support::{
    InferenceEndpoint, InferenceRequestMatcher, MockInferenceServer, ScriptedResponse,
};

const USER_IMAGE: &str = "data:image/png;base64,USERIMAGEMARK";
const SECOND_USER_IMAGE: &str = "data:image/png;base64,SECONDUSERIMAGEMARK";
const TOOL_IMAGE: &str = "data:image/png;base64,TOOLIMAGEMARK";
const TEXT_ONLY: &str = "text-only-model";
const VISION: &str = "vision-model";
const SILENT: &str = "silent-model";

/// Every gateway message as debug text; the ones that wait for an ack are answered so a turn never blocks.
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

/// A catalog row for model `id` on the server's base URL, as that URL's list gives it.
fn catalog_row(
    server: &MockInferenceServer,
    id: &str,
    supports_images: Option<bool>,
) -> crate::agent::config::ModelEntry {
    crate::agent::config::ModelEntry::from_config_entry(&crate::agent::config::ModelEntryConfig {
        model: id.into(),
        base_url: server.url(),
        context_window: std::num::NonZeroU64::new(200_000).unwrap(),
        supports_images,
        supports_images_route: Some(server.url()),
        ..Default::default()
    })
}

/// A session whose sampler talks to `server` through the production event drainer, with one catalog row per
/// image verdict on the server's base URL.
async fn actor_on(
    server: &MockInferenceServer,
) -> (Arc<SessionActor>, Arc<parking_lot::Mutex<String>>) {
    actor_gated_on(server, None).await
}

/// [`actor_on`] whose turn requests wait for a permit from `sampling_gate`, as a subagent's do.
async fn actor_gated_on(
    server: &MockInferenceServer,
    sampling_gate: Option<Arc<tokio::sync::Semaphore>>,
) -> (Arc<SessionActor>, Arc<parking_lot::Mutex<String>>) {
    let (event_tx, mut event_rx) =
        tokio::sync::mpsc::unbounded_channel::<xai_grok_sampler::SamplingEvent>();
    let sampler = xai_grok_sampler::SamplerActor::spawn(
        xai_grok_sampler::SamplerConfig {
            base_url: server.url(),
            model: "test".to_string(),
            api_backend: xai_grok_sampler::ApiBackend::Responses,
            context_window: 256_000,
            idle_timeout_secs: Some(30),
            ..Default::default()
        },
        xai_grok_sampler::RetryPolicy::default(),
        event_tx,
    );
    let (gateway_tx, gateway_rx) = tokio::sync::mpsc::unbounded_channel();
    let seen = collect_gateway(gateway_rx);
    let (persistence_tx, _) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
    let mut actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
    actor.sampler_handle = sampler;
    actor.sampling_gate = sampling_gate;
    for (id, supports_images) in [
        (TEXT_ONLY, Some(false)),
        (VISION, Some(true)),
        (SILENT, None),
    ] {
        actor
            .models_manager
            .insert_test_entry(id, catalog_row(server, id, supports_images));
    }
    let actor = Arc::new(actor);
    let drainer = Arc::clone(&actor);
    tokio::task::spawn_local(async move {
        while let Some(event) = event_rx.recv().await {
            drainer.handle_sampling_event(event).await;
        }
    });
    (actor, seen)
}

/// What a model switch changes for routing: the selected catalog key and the session's sampling config.
async fn switch_to(actor: &SessionActor, server: &MockInferenceServer, id: &str) {
    actor
        .selected_model_key
        .replace(Some(acp::ModelId::new(id)));
    let mut cfg = actor
        .chat_state_handle
        .get_sampling_config()
        .await
        .expect("test actor has sampling config");
    cfg.model = id.to_string();
    cfg.base_url = server.url();
    cfg.api_backend = xai_grok_sampling_types::ApiBackend::Responses;
    actor.chat_state_handle.update_sampling_config(cfg);
}

/// A user message with `user_images`, then a `read_file` call whose result holds [`TOOL_IMAGE`].
fn seed_history(actor: &SessionActor, user_images: &[&str]) {
    let mut user = match ConversationItem::user("look at these") {
        ConversationItem::User(u) => u,
        _ => unreachable!(),
    };
    for url in user_images {
        user.add_image(*url);
    }
    actor.chat_state_handle.replace_conversation(vec![
        ConversationItem::system("you are a coding agent"),
        ConversationItem::User(user),
        ConversationItem::Assistant(AssistantItem {
            content: String::new().into(),
            tool_calls: vec![ToolCall {
                id: "tc1".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
            }],
            model_id: None,
            model_fingerprint: None,
            reasoning_effort: None,
        }),
        ConversationItem::tool_result_with_images(
            "tc1",
            "Read image file: shot.png",
            vec![ContentPart::Image {
                url: Arc::from(TOOL_IMAGE),
            }],
        ),
    ]);
}

async fn build(actor: &SessionActor, req_id: &str) -> ConversationRequest {
    actor
        .chat_state_handle
        .build_request(
            Vec::new(),
            None,
            actor.session_id_string(),
            req_id.to_string(),
        )
        .await
        .expect("chat state actor should be alive")
}

async fn send(actor: &Arc<SessionActor>, request: ConversationRequest) {
    let mut budget = actor.rate_limit_wait_budget(None);
    actor
        .run_turn_via_sampler(
            request,
            &mut budget,
            transient_state(0, false),
            false,
            TurnParkState::Fresh,
        )
        .await
        .expect("the turn succeeds");
}

/// The body of every turn request the server got, in order.
fn turn_bodies(server: &MockInferenceServer) -> Vec<String> {
    bodies_at(server, "/v1/responses")
}

/// The body of every request the server got on `path`, in order.
fn bodies_at(server: &MockInferenceServer, path: &str) -> Vec<String> {
    server
        .requests()
        .into_iter()
        .filter(|r| r.path == path)
        .map(|r| r.body.map(|b| b.to_string()).unwrap_or_default())
        .collect()
}

/// Every image URL in saved history, user images and tool-result images alike.
async fn history_images(actor: &SessionActor) -> Vec<String> {
    let conv = actor.chat_state_handle.get_conversation().await;
    let mut urls = Vec::new();
    for item in &conv {
        let parts = match item {
            ConversationItem::User(u) => u.content.as_slice(),
            ConversationItem::ToolResult(t) => t.images.as_slice(),
            _ => continue,
        };
        for part in parts {
            if let ContentPart::Image { url } = part {
                urls.push(url.to_string());
            }
        }
    }
    urls
}

fn assert_no_image(body: &str, what: &str) {
    assert!(
        !body.contains("data:image/"),
        "{what}: no image is sent: {body}"
    );
    assert!(
        body.contains(IMAGE_OMITTED_NO_VISION),
        "{what}: the note is sent: {body}"
    );
}

fn assert_images(body: &str, what: &str) {
    assert!(
        body.contains(USER_IMAGE) && body.contains(TOOL_IMAGE),
        "{what}: the user image and the tool image are sent: {body}"
    );
    assert!(
        !body.contains(IMAGE_OMITTED_NO_VISION),
        "{what}: no note: {body}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn text_only_route_sends_no_image_and_history_keeps_them() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            let (actor, _) = actor_on(&server).await;
            switch_to(&actor, &server, TEXT_ONLY).await;
            seed_history(&actor, &[USER_IMAGE]);

            send(&actor, build(&actor, "req-text-only").await).await;

            let bodies = turn_bodies(&server);
            assert_eq!(bodies.len(), 1, "one request: {bodies:?}");
            assert_no_image(&bodies[0], "text-only route");
            assert_eq!(
                bodies[0].matches(IMAGE_OMITTED_NO_VISION).count(),
                2,
                "one note per image: {}",
                bodies[0]
            );
            assert_eq!(
                history_images(&actor).await,
                [USER_IMAGE, TOOL_IMAGE],
                "saved history keeps both images"
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn switch_from_text_only_to_vision_sends_the_images_again() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            let (actor, _) = actor_on(&server).await;
            switch_to(&actor, &server, TEXT_ONLY).await;
            seed_history(&actor, &[USER_IMAGE]);
            send(&actor, build(&actor, "req-text-only").await).await;

            switch_to(&actor, &server, VISION).await;
            send(&actor, build(&actor, "req-vision").await).await;

            let bodies = turn_bodies(&server);
            assert_eq!(bodies.len(), 2, "two requests: {bodies:?}");
            assert_no_image(&bodies[0], "before the switch");
            assert_images(&bodies[1], "after the switch to a vision model");
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn switch_from_vision_to_text_only_after_tool_images_sends_no_image() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            let (actor, _) = actor_on(&server).await;
            switch_to(&actor, &server, VISION).await;
            seed_history(&actor, &[USER_IMAGE]);
            send(&actor, build(&actor, "req-vision").await).await;

            switch_to(&actor, &server, TEXT_ONLY).await;
            send(&actor, build(&actor, "req-text-only").await).await;

            let bodies = turn_bodies(&server);
            assert_eq!(bodies.len(), 2, "two requests: {bodies:?}");
            assert_images(&bodies[0], "before the switch");
            assert_no_image(&bodies[1], "after the switch to a text-only model");
            assert_eq!(history_images(&actor).await, [USER_IMAGE, TOOL_IMAGE]);
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn unknown_image_support_sends_images_unchanged() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            let (actor, _) = actor_on(&server).await;
            seed_history(&actor, &[USER_IMAGE]);
            for id in [SILENT, "unlisted-model"] {
                switch_to(&actor, &server, id).await;
                send(&actor, build(&actor, id).await).await;
            }

            let bodies = turn_bodies(&server);
            assert_eq!(bodies.len(), 2, "two requests: {bodies:?}");
            assert_images(&bodies[0], "a catalog row that does not say");
            assert_images(&bodies[1], "a model with no catalog row");
        })
        .await;
}

/// Sends one turn for `model` to `base_url` with `query`, both as the session's sampling config holds them,
/// and returns the query and body of the request the server got.
async fn routed_turn(
    actor: &Arc<SessionActor>,
    server: &MockInferenceServer,
    model: &str,
    base_url: String,
    query: &[(&str, &str)],
) -> (Option<String>, String) {
    routed_turn_on(
        actor,
        server,
        xai_grok_sampling_types::ApiBackend::Responses,
        model,
        base_url,
        query,
    )
    .await
}

/// [`routed_turn`] on the `backend` wire.
async fn routed_turn_on(
    actor: &Arc<SessionActor>,
    server: &MockInferenceServer,
    backend: xai_grok_sampling_types::ApiBackend,
    model: &str,
    base_url: String,
    query: &[(&str, &str)],
) -> (Option<String>, String) {
    let path = match backend {
        xai_grok_sampling_types::ApiBackend::ChatCompletions => "/v1/chat/completions",
        xai_grok_sampling_types::ApiBackend::Responses => "/v1/responses",
        xai_grok_sampling_types::ApiBackend::Messages => "/v1/messages",
    };
    actor
        .selected_model_key
        .replace(Some(acp::ModelId::new(model)));
    let mut cfg = actor
        .chat_state_handle
        .get_sampling_config()
        .await
        .expect("test actor has sampling config");
    cfg.model = model.to_owned();
    cfg.base_url = base_url;
    cfg.query_params = query
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    cfg.api_backend = backend;
    actor.chat_state_handle.update_sampling_config(cfg);
    let before = server.requests().len();
    send(actor, build(actor, &format!("req-{before}")).await).await;
    let turns: Vec<_> = server.requests()[before..]
        .iter()
        .filter(|r| r.path == path)
        .cloned()
        .collect();
    assert_eq!(turns.len(), 1, "one request: {turns:?}");
    let body = turns[0]
        .body
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default();
    (turns[0].query.clone(), body)
}

/// A routing query can pick another backend behind the same base URL and model, and no catalog row speaks for it,
/// whether the query rides in `base_url` or in `query_params`.
#[tokio::test(flavor = "current_thread")]
async fn a_query_routed_request_sends_images_whatever_the_row_says() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            let (actor, _) = actor_on(&server).await;
            seed_history(&actor, &[USER_IMAGE]);

            for (base_url, query) in [
                (server.url(), &[("route", "vision")][..]),
                (format!("{}?route=vision", server.url()), &[][..]),
            ] {
                let (sent_query, body) =
                    routed_turn(&actor, &server, TEXT_ONLY, base_url.clone(), query).await;
                assert_eq!(sent_query.as_deref(), Some("route=vision"), "{base_url}");
                assert_images(
                    &body,
                    &format!("a query-routed request to a model listed text-only ({base_url})"),
                );
            }
        })
        .await;
}

/// A row whose `baseUrl` holds a routing query binds its flag to that URL, query included: a request to that URL
/// is judged by the row whether its query rides in `base_url` or in `query_params`.
#[tokio::test(flavor = "current_thread")]
async fn a_flag_bound_to_a_query_url_holds_for_that_url_however_it_is_spelled() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            server.set_models(vec![
                xai_grok_test_support::MockModelEntry::new(LISTED)
                    .with_supports_images(false)
                    .with_base_url(format!("{}?route=text", server.url())),
            ]);
            let (actor, _) = actor_on(&server).await;
            load_listing(&actor, &server, &server).await;
            seed_history(&actor, &[USER_IMAGE]);

            for (base_url, query) in [
                (format!("{}?route=text", server.url()), &[][..]),
                (server.url(), &[("route", "text")][..]),
            ] {
                let (sent_query, body) =
                    routed_turn(&actor, &server, LISTED, base_url.clone(), query).await;
                assert_eq!(sent_query.as_deref(), Some("route=text"), "{base_url}");
                assert_no_image(&body, &format!("the URL the flag is bound to ({base_url})"));
            }
        })
        .await;
}

/// The server would reject the distinct images with an uncoded 400, which a strip cannot pin on one of them.
/// A text-only route never sends them, so there is nothing to strip and no retry.
#[tokio::test(flavor = "current_thread")]
async fn text_only_route_with_distinct_images_makes_no_strip_and_no_retry() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            let reject = ScriptedResponse::json(
                400,
                serde_json::json!({"error": "Could not process image"}),
            );
            let _foreground = server.expect_response(
                "reject-images-foreground",
                InferenceRequestMatcher::foreground_containing(
                    InferenceEndpoint::Responses,
                    "data:image/",
                ),
                reject.clone(),
            );
            let _auxiliary = server.expect_response(
                "reject-images-auxiliary",
                InferenceRequestMatcher::auxiliary_containing(
                    InferenceEndpoint::Responses,
                    "data:image/",
                ),
                reject,
            );
            let (actor, seen) = actor_on(&server).await;
            switch_to(&actor, &server, TEXT_ONLY).await;
            seed_history(&actor, &[USER_IMAGE, SECOND_USER_IMAGE]);

            send(&actor, build(&actor, "req-distinct-images").await).await;

            let bodies = turn_bodies(&server);
            assert_eq!(bodies.len(), 1, "one request, no retry: {bodies:?}");
            assert_no_image(&bodies[0], "text-only route");
            assert!(
                actor.pending_image_strip.lock().is_empty(),
                "no strip is pending"
            );
            let notes = seen.lock().clone();
            assert!(
                !notes.contains("left out of the retry"),
                "no strip note reaches the user: {notes}"
            );
            assert_eq!(
                history_images(&actor).await,
                [USER_IMAGE, SECOND_USER_IMAGE, TOOL_IMAGE],
                "saved history keeps every image"
            );
        })
        .await;
}

fn too_large() -> ScriptedResponse {
    ScriptedResponse::json(
        413,
        serde_json::json!({"error": "request entity too large"}),
    )
}

fn invalid_image() -> ScriptedResponse {
    ScriptedResponse::json(
        400,
        serde_json::json!({"code": "invalid_image", "error": "Invalid PNG image."}),
    )
}

/// [`send`] for a turn that may fail.
async fn try_send(actor: &Arc<SessionActor>, request: ConversationRequest) {
    let mut budget = actor.rate_limit_wait_budget(None);
    let _ = actor
        .run_turn_via_sampler(
            request,
            &mut budget,
            transient_state(0, false),
            false,
            TurnParkState::Fresh,
        )
        .await;
}

/// A refusal of a request that held no image says nothing about the images history keeps: no strip, no retry.
/// The coded `invalid_image` case has one unique image, which a strip would remove from history.
#[tokio::test(flavor = "current_thread")]
async fn a_text_only_route_refusal_strips_no_image() {
    for (what, refusal, user_images, kept) in [
        ("413", too_large(), USER_IMAGE, [USER_IMAGE, TOOL_IMAGE]),
        (
            "invalid_image",
            invalid_image(),
            TOOL_IMAGE,
            [TOOL_IMAGE, TOOL_IMAGE],
        ),
    ] {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let server = MockInferenceServer::start()
                    .await
                    .expect("mock inference server");
                server.enqueue_response("/v1/responses", refusal);
                let (actor, seen) = actor_on(&server).await;
                switch_to(&actor, &server, TEXT_ONLY).await;
                seed_history(&actor, &[user_images]);

                try_send(&actor, build(&actor, "req-refused").await).await;

                let bodies = turn_bodies(&server);
                assert_eq!(bodies.len(), 1, "{what}: one request, no retry: {bodies:?}");
                assert_no_image(&bodies[0], what);
                assert!(
                    actor.pending_image_strip.lock().is_empty(),
                    "{what}: no strip is pending"
                );
                let notes = seen.lock().clone();
                assert!(
                    !notes.contains("left out of"),
                    "{what}: no strip note reaches the user: {notes}"
                );
                assert_eq!(
                    history_images(&actor).await,
                    kept,
                    "{what}: saved history keeps every image"
                );
            })
            .await;
    }
}

/// An attempt that sent its image is still stripped and retried; a coded `invalid_image` of one unique image
/// still removes it from history.
#[tokio::test(flavor = "current_thread")]
async fn a_vision_route_refusal_strips_the_image_it_sent() {
    let none: [&str; 0] = [];
    for (what, refusal, kept) in [
        ("413", too_large(), &[TOOL_IMAGE, TOOL_IMAGE][..]),
        ("invalid_image", invalid_image(), &none[..]),
    ] {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let server = MockInferenceServer::start()
                    .await
                    .expect("mock inference server");
                server.enqueue_response("/v1/responses", refusal);
                let (actor, _) = actor_on(&server).await;
                switch_to(&actor, &server, VISION).await;
                seed_history(&actor, &[TOOL_IMAGE]);

                send(&actor, build(&actor, "req-refused").await).await;

                let bodies = turn_bodies(&server);
                assert_eq!(bodies.len(), 2, "{what}: a strip retry: {bodies:?}");
                assert!(
                    bodies[0].contains(TOOL_IMAGE),
                    "{what}: the first attempt sends the image: {}",
                    bodies[0]
                );
                assert!(
                    !bodies[1].contains("data:image/") && bodies[1].contains("[image removed"),
                    "{what}: the retry carries the strip placeholder: {}",
                    bodies[1]
                );
                assert_eq!(history_images(&actor).await, kept, "{what}: history");
            })
            .await;
    }
}

const CODE_IMAGE: &str = "data:image/png;base64,CODEIMAGEMARK";
const CODE_LOGS: &str = "CODELOGSMARK";

/// A hosted code-interpreter call whose outputs are [`CODE_LOGS`] and [`CODE_IMAGE`], replayed as a Responses item.
fn seed_code_interpreter_history(actor: &SessionActor) {
    use xai_grok_sampling_types::rs;
    actor.chat_state_handle.replace_conversation(vec![
        ConversationItem::system("you are a coding agent"),
        ConversationItem::user("plot it"),
        ConversationItem::BackendToolCall(xai_grok_sampling_types::BackendToolCallItem {
            kind: xai_grok_sampling_types::BackendToolKind::CodeInterpreter(
                rs::CodeInterpreterToolCall {
                    code: Some("plot()".to_owned()),
                    container_id: "cntr_1".to_owned(),
                    id: "ci_1".to_owned(),
                    outputs: Some(vec![
                        rs::CodeInterpreterToolCallOutput::Logs(rs::CodeInterpreterOutputLogs {
                            logs: CODE_LOGS.to_owned(),
                        }),
                        rs::CodeInterpreterToolCallOutput::Image(rs::CodeInterpreterOutputImage {
                            url: CODE_IMAGE.to_owned(),
                        }),
                    ]),
                    status: rs::CodeInterpreterToolCallStatus::Completed,
                },
            ),
        }),
        ConversationItem::assistant("here is the plot"),
        ConversationItem::user("and now?"),
    ]);
}

/// The saved code-interpreter call's outputs, as JSON.
async fn history_code_interpreter_outputs(actor: &SessionActor) -> String {
    let conv = actor.chat_state_handle.get_conversation().await;
    conv.iter()
        .find_map(|item| match item {
            ConversationItem::BackendToolCall(call) => match &call.kind {
                xai_grok_sampling_types::BackendToolKind::CodeInterpreter(ci) => {
                    Some(serde_json::to_string(&ci.outputs).unwrap())
                }
                _ => None,
            },
            _ => None,
        })
        .expect("history keeps the code-interpreter call")
}

#[tokio::test(flavor = "current_thread")]
async fn a_text_only_route_sends_no_code_interpreter_image() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            let (actor, _) = actor_on(&server).await;
            switch_to(&actor, &server, TEXT_ONLY).await;
            seed_code_interpreter_history(&actor);

            send(&actor, build(&actor, "req-code-text-only").await).await;

            let bodies = turn_bodies(&server);
            assert_eq!(bodies.len(), 1, "one request: {bodies:?}");
            assert!(
                bodies[0].contains("code_interpreter_call") && bodies[0].contains(CODE_LOGS),
                "the call and its logs are replayed: {}",
                bodies[0]
            );
            assert_no_image(&bodies[0], "text-only route");
            let outputs = history_code_interpreter_outputs(&actor).await;
            assert!(
                outputs.contains(CODE_IMAGE) && outputs.contains(CODE_LOGS),
                "saved history keeps the image and the logs: {outputs}"
            );
            assert!(!outputs.contains(IMAGE_OMITTED_NO_VISION), "{outputs}");
        })
        .await;
}

/// A code-interpreter image a vision route sent is one the strip retry knows.
#[tokio::test(flavor = "current_thread")]
async fn a_vision_route_sends_a_code_interpreter_image_and_strips_it_on_refusal() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            server.enqueue_response("/v1/responses", invalid_image());
            let (actor, _) = actor_on(&server).await;
            switch_to(&actor, &server, VISION).await;
            seed_code_interpreter_history(&actor);

            try_send(&actor, build(&actor, "req-code-vision").await).await;

            let bodies = turn_bodies(&server);
            assert_eq!(bodies.len(), 2, "a strip retry: {bodies:?}");
            assert!(
                bodies[0].contains(CODE_IMAGE) && !bodies[0].contains(IMAGE_OMITTED_NO_VISION),
                "the first attempt sends the image: {}",
                bodies[0]
            );
            assert!(
                !bodies[1].contains("data:image/")
                    && bodies[1].contains("[image removed")
                    && bodies[1].contains(CODE_LOGS),
                "the retry carries the strip placeholder and the logs: {}",
                bodies[1]
            );
        })
        .await;
}

/// Chat Completions and Messages send a hosted call as a text summary, so its image never counts as sent there.
#[tokio::test(flavor = "current_thread")]
async fn a_code_interpreter_image_counts_as_sent_only_on_the_responses_wire() {
    use xai_grok_sampling_types::ApiBackend;
    for (backend, path, requests) in [
        (ApiBackend::ChatCompletions, "/v1/chat/completions", 1),
        (ApiBackend::Messages, "/v1/messages", 1),
        (ApiBackend::Responses, "/v1/responses", 2),
    ] {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let server = MockInferenceServer::start()
                    .await
                    .expect("mock inference server");
                server.enqueue_response(path, too_large());
                let (actor, seen) = actor_on(&server).await;
                switch_to(&actor, &server, VISION).await;
                let mut cfg = actor
                    .chat_state_handle
                    .get_sampling_config()
                    .await
                    .expect("test actor has sampling config");
                cfg.api_backend = backend.clone();
                actor.chat_state_handle.update_sampling_config(cfg);
                seed_code_interpreter_history(&actor);

                try_send(&actor, build(&actor, "req-code-413").await).await;

                let bodies = bodies_at(&server, path);
                assert_eq!(bodies.len(), requests, "{backend:?}: {bodies:?}");
                let notes = seen.lock().clone();
                if requests == 1 {
                    assert!(
                        !bodies[0].contains(CODE_IMAGE),
                        "{backend:?}: the call goes as text: {}",
                        bodies[0]
                    );
                    assert!(
                        !notes.contains("left out of"),
                        "{backend:?}: no strip note reaches the user: {notes}"
                    );
                } else {
                    assert!(bodies[0].contains(CODE_IMAGE), "{}", bodies[0]);
                    assert!(
                        !bodies[1].contains(CODE_IMAGE) && bodies[1].contains("[image removed"),
                        "{backend:?}: the retry carries the strip placeholder: {}",
                        bodies[1]
                    );
                }
                assert!(
                    history_code_interpreter_outputs(&actor)
                        .await
                        .contains(CODE_IMAGE),
                    "{backend:?}: saved history keeps the image"
                );
            })
            .await;
    }
}

/// The request keeps the model it was built for, so the verdict follows that model, not the one selected when
/// the request leaves.
#[tokio::test(flavor = "current_thread")]
async fn a_switch_after_the_build_judges_images_by_the_model_sent() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            let (actor, _) = actor_on(&server).await;
            seed_history(&actor, &[USER_IMAGE]);

            switch_to(&actor, &server, VISION).await;
            let built_for_vision = build(&actor, "req-built-for-vision").await;
            switch_to(&actor, &server, TEXT_ONLY).await;
            send(&actor, built_for_vision).await;

            let built_for_text_only = build(&actor, "req-built-for-text-only").await;
            switch_to(&actor, &server, VISION).await;
            send(&actor, built_for_text_only).await;

            let bodies = turn_bodies(&server);
            assert_eq!(bodies.len(), 2, "two requests: {bodies:?}");
            assert!(
                bodies[0].contains(&format!("\"model\":\"{VISION}\"")),
                "{}",
                bodies[0]
            );
            assert_images(&bodies[0], "built for the vision model");
            assert!(
                bodies[1].contains(&format!("\"model\":\"{TEXT_ONLY}\"")),
                "{}",
                bodies[1]
            );
            assert_no_image(&bodies[1], "built for the text-only model");
        })
        .await;
}

/// Compaction sends the history through a client of its own, on either wire format; that copy carries no image
/// to a text-only route either. The summary is refused so the history stays, and it still holds every image.
#[tokio::test(flavor = "current_thread")]
async fn compaction_on_a_text_only_route_sends_no_image() {
    for (backend, path) in [
        (
            xai_grok_sampling_types::ApiBackend::Responses,
            "/v1/responses",
        ),
        (
            xai_grok_sampling_types::ApiBackend::ChatCompletions,
            "/v1/chat/completions",
        ),
    ] {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let server = MockInferenceServer::start()
                    .await
                    .expect("mock inference server");
                server.enqueue_response(
                    path,
                    ScriptedResponse::json(400, serde_json::json!({"error": "summary refused"})),
                );
                let (actor, _) = actor_on(&server).await;
                switch_to(&actor, &server, TEXT_ONLY).await;
                let mut cfg = actor
                    .chat_state_handle
                    .get_sampling_config()
                    .await
                    .expect("test actor has sampling config");
                cfg.api_backend = backend.clone();
                actor.chat_state_handle.update_sampling_config(cfg);
                seed_history(&actor, &[USER_IMAGE]);

                let _ = actor
                    .run_compact_only(
                        super::compaction::AutoCompactTriggerInfo {
                            tokens_used: 180_000,
                            context_window: 200_000,
                            percentage: 90,
                            reason_override: None,
                        },
                        false,
                    )
                    .await;

                let bodies = bodies_at(&server, path);
                assert!(!bodies.is_empty(), "{backend:?}: compaction sent a request");
                for body in &bodies {
                    assert_no_image(body, &format!("{backend:?} compaction"));
                }
                assert_eq!(history_images(&actor).await, [USER_IMAGE, TOOL_IMAGE]);
            })
            .await;
    }
}

/// The verdict is taken when the request leaves, after the wait for a sampling permit: a catalog change during
/// the wait decides, in both directions.
#[tokio::test(flavor = "current_thread")]
async fn a_catalog_change_while_the_request_waits_for_a_permit_decides() {
    const FLIPPING: &str = "flipping-model";
    for (at_build, at_send) in [(Some(false), Some(true)), (Some(true), Some(false))] {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let server = MockInferenceServer::start()
                    .await
                    .expect("mock inference server");
                let gate = Arc::new(tokio::sync::Semaphore::new(1));
                let (actor, _) = actor_gated_on(&server, Some(Arc::clone(&gate))).await;
                actor
                    .models_manager
                    .insert_test_entry(FLIPPING, catalog_row(&server, FLIPPING, at_build));
                switch_to(&actor, &server, FLIPPING).await;
                seed_history(&actor, &[USER_IMAGE]);
                let request = build(&actor, "req-waits-for-permit").await;

                let held = Arc::clone(&gate).acquire_owned().await.expect("permit");
                let sender = Arc::clone(&actor);
                let sent = tokio::task::spawn_local(async move { send(&sender, request).await });
                for _ in 0..1_000 {
                    if !actor.turn_stream_drained.lock().is_empty() {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                assert!(
                    !actor.turn_stream_drained.lock().is_empty(),
                    "the request reached the permit wait"
                );
                tokio::task::yield_now().await;
                assert!(
                    turn_bodies(&server).is_empty(),
                    "nothing left before the permit"
                );
                actor
                    .models_manager
                    .insert_test_entry(FLIPPING, catalog_row(&server, FLIPPING, at_send));
                drop(held);
                sent.await.expect("send task");

                let bodies = turn_bodies(&server);
                assert_eq!(bodies.len(), 1, "one request: {bodies:?}");
                if at_send == Some(false) {
                    assert_no_image(&bodies[0], "text-only when it left");
                } else {
                    assert_images(&bodies[0], "vision when it left");
                }
            })
            .await;
    }
}

/// A side call replays the history through its own client; on a text-only route it sends no image.
#[tokio::test(flavor = "current_thread")]
async fn a_side_call_on_a_text_only_route_sends_no_image() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start()
                .await
                .expect("mock inference server");
            server.set_response("an answer");
            let (actor, _) = actor_on(&server).await;
            *actor.agent.borrow_mut() = test_agent_with_goal_tool().await;
            switch_to(&actor, &server, TEXT_ONLY).await;
            seed_history(&actor, &[USER_IMAGE]);

            actor
                .handle_side_question("what is in the picture?", Vec::new())
                .await
                .expect("the side question succeeds");

            let bodies = turn_bodies(&server);
            assert_eq!(bodies.len(), 1, "one side call: {bodies:?}");
            assert_no_image(&bodies[0], "side call");
            assert_eq!(history_images(&actor).await, [USER_IMAGE, TOOL_IMAGE]);
        })
        .await;
}

/// The rows `/models` at `list_url` gives when requests go to `models_base_url`, fetched as at startup.
async fn fetch_catalog(
    list_url: String,
    models_base_url: String,
) -> Vec<crate::agent::config::ModelEntryConfig> {
    use crate::remote::ModelSource as _;
    let endpoints = crate::agent::config::EndpointsConfig::from_config_value(
        &toml::from_str(&format!(
            "[endpoints]\nmodels_list_url = \"{list_url}\"\nmodels_base_url = \"{models_base_url}\""
        ))
        .expect("endpoints toml"),
    );
    tokio::task::spawn_blocking(move || {
        crate::remote::active_model_source(
            &endpoints,
            crate::agent::remote_config::ModelFetchAuth::CustomEndpoint,
        )
        .fetch(None)
    })
    .await
    .expect("fetch task")
    .expect("the list fetch succeeds")
    .models
}

const LISTED: &str = "listed-text-only";

/// Loads the catalog `/models` on `lister` gives, for requests to `models_base`, into the session.
async fn load_listing(
    actor: &SessionActor,
    lister: &MockInferenceServer,
    models_base: &MockInferenceServer,
) {
    load_rows(actor, format!("{}/models", lister.url()), models_base.url()).await;
}

/// Loads the rows `/models` at `list_url` gives, for requests to `models_base_url`, into the session.
async fn load_rows(actor: &SessionActor, list_url: String, models_base_url: String) {
    for row in fetch_catalog(list_url, models_base_url).await {
        let key = row.id.clone().unwrap_or_else(|| row.model.clone());
        actor.models_manager.insert_test_entry(
            key,
            crate::agent::config::ModelEntry::from_config_entry(&row),
        );
    }
}

/// Loads the catalog `/models` on `lister` gives into the session, then sends one `LISTED` turn to `inference`.
async fn send_after_listing(
    actor: &Arc<SessionActor>,
    inference: &MockInferenceServer,
    lister: &MockInferenceServer,
    req_id: &str,
) {
    load_listing(actor, lister, inference).await;
    switch_to(actor, inference, LISTED).await;
    send(actor, build(actor, req_id).await).await;
}

/// A `supportsImages` flag speaks for the endpoint whose `/models` listed it, or for a `baseUrl` its row names.
/// A list read from another endpoint says nothing else about the one requests go to, so images go there unchanged.
#[tokio::test(flavor = "current_thread")]
async fn a_flag_listed_by_another_endpoint_leaves_images_in() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let text_only =
                || xai_grok_test_support::MockModelEntry::new(LISTED).with_supports_images(false);
            let lister = MockInferenceServer::start_with_models(vec![text_only()])
                .await
                .expect("list server");
            let inference = MockInferenceServer::start_with_models(vec![text_only()])
                .await
                .expect("inference server");
            let (actor, _) = actor_on(&inference).await;
            seed_history(&actor, &[USER_IMAGE]);

            send_after_listing(&actor, &inference, &lister, "req-listed-elsewhere").await;
            send_after_listing(&actor, &inference, &inference, "req-listed-here").await;
            lister.set_models(vec![text_only().with_base_url(inference.url())]);
            send_after_listing(&actor, &inference, &lister, "req-row-names-base").await;

            let bodies = turn_bodies(&inference);
            assert_eq!(bodies.len(), 3, "three requests: {bodies:?}");
            assert_images(&bodies[0], "a list from another endpoint");
            assert_no_image(&bodies[1], "the endpoint's own list");
            assert_no_image(&bodies[2], "a row bound to the endpoint by its baseUrl");
        })
        .await;
}

/// A list read with a routing query speaks for the URL with that query. Rows that name no `baseUrl` keep their
/// flag when requests go to that URL, in either spelling, and read unknown when requests go to the URL without it.
#[tokio::test(flavor = "current_thread")]
async fn a_listing_read_with_a_query_binds_its_flags_to_that_query() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start_with_models(vec![
                xai_grok_test_support::MockModelEntry::new(LISTED).with_supports_images(false),
            ])
            .await
            .expect("mock inference server");
            let (actor, _) = actor_on(&server).await;
            seed_history(&actor, &[USER_IMAGE]);
            let list_url = format!("{}/models?route=text", server.url());
            let routed = format!("{}?route=text", server.url());

            load_rows(&actor, list_url.clone(), routed.clone()).await;
            for (base_url, query) in [
                (routed.clone(), &[][..]),
                (server.url(), &[("route", "text")][..]),
            ] {
                let (sent_query, body) =
                    routed_turn(&actor, &server, LISTED, base_url.clone(), query).await;
                assert_eq!(sent_query.as_deref(), Some("route=text"), "{base_url}");
                assert_no_image(&body, &format!("the URL the list was read at ({base_url})"));
            }

            load_rows(&actor, list_url, server.url()).await;
            let (sent_query, body) = routed_turn(&actor, &server, LISTED, server.url(), &[]).await;
            assert_eq!(sent_query, None);
            assert_images(&body, "the URL without the list's query");
            assert_eq!(server.request_count_for("/v1/models"), 2);
        })
        .await;
}

/// A list read with a routing query holds for requests whose settings add that query to an inference base without
/// it, from the provider or from the model, and for no other query.
#[tokio::test(flavor = "current_thread")]
async fn a_listing_read_with_a_query_holds_when_settings_add_that_query() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start_with_models(vec![
                xai_grok_test_support::MockModelEntry::new(LISTED).with_supports_images(false),
            ])
            .await
            .expect("mock inference server");
            let (actor, _) = actor_on(&server).await;
            seed_history(&actor, &[USER_IMAGE]);
            let listed: indexmap::IndexMap<_, _> =
                fetch_catalog(format!("{}/models?route=text", server.url()), server.url())
                    .await
                    .iter()
                    .map(|row| {
                        (
                            row.id.clone().unwrap_or_else(|| row.model.clone()),
                            crate::agent::config::ModelEntry::from_config_entry(row),
                        )
                    })
                    .collect();
            let provider = |route: &str| {
                format!(
                    "[model_providers.gw.query_params]\nroute = \"{route}\"\n\
                     [model.\"{LISTED}\"]\nmodel_provider = \"gw\""
                )
            };
            for (settings, toml, sent, images) in [
                ("provider", provider("text"), "route=text", false),
                (
                    "model",
                    format!("[model.\"{LISTED}\"]\nquery_params = {{ route = \"text\" }}"),
                    "route=text",
                    false,
                ),
                (
                    "another provider query",
                    provider("vision"),
                    "route=vision",
                    true,
                ),
            ] {
                let cfg = crate::agent::config::Config::new_from_toml_cfg(
                    &toml::from_str(&toml).expect("settings toml"),
                )
                .expect("settings");
                let row =
                    crate::agent::remote_config::resolve_model_catalog(&cfg, Some(listed.clone()))
                        [LISTED]
                        .clone();
                actor.models_manager.insert_test_entry(LISTED, row.clone());
                let sampling = crate::agent::config::sampling_config_for_model(
                    &row,
                    crate::agent::config::resolve_credentials(&row, None),
                    None,
                    None,
                    None,
                    None,
                );
                let query: Vec<_> = sampling
                    .query_params
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                let (sent_query, body) =
                    routed_turn(&actor, &server, LISTED, sampling.base_url.clone(), &query).await;
                assert_eq!(sent_query.as_deref(), Some(sent), "{settings}");
                if images {
                    assert_images(&body, settings);
                } else {
                    assert_no_image(&body, settings);
                }
            }
        })
        .await;
}

/// A list read at a query value that ends in a slash speaks for that value whole. A request to the value without the
/// slash, also one whose base URL spells the slash (the sampler sends it without), goes to another route, so it sends
/// its images and no `extra_body` effort. A request that sends the value with its slash, and a list read without the
/// slash, match their route.
#[tokio::test(flavor = "current_thread")]
async fn a_listing_read_at_a_query_value_ending_in_a_slash_speaks_only_for_that_value() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = MockInferenceServer::start_with_models(vec![
                xai_grok_test_support::MockModelEntry::new(LISTED)
                    .with_supports_images(false)
                    .with_owned_by("mlx-node")
                    .with_reasoning_efforts(vec![
                        serde_json::json!({ "value": "high", "label": "High", "default": true }),
                    ]),
            ])
            .await
            .expect("mock inference server");
            let (actor, _) = actor_on(&server).await;
            seed_history(&actor, &[USER_IMAGE]);
            let mut cfg = actor
                .chat_state_handle
                .get_sampling_config()
                .await
                .expect("test actor has sampling config");
            cfg.reasoning_effort = Some(xai_grok_sampling_types::ReasoningEffort::High);
            actor.chat_state_handle.update_sampling_config(cfg);
            let image_marks = [USER_IMAGE, TOOL_IMAGE]
                .map(|url| url.split_once(";base64,").expect("a data URL").1.to_owned());

            for (listed_at, base_url, query, sent, listed_route) in [
                (
                    "route=text/",
                    format!("{}?route=text", server.url()),
                    &[][..],
                    "route=text",
                    false,
                ),
                (
                    "route=text/",
                    format!("{}?route=text/", server.url()),
                    &[][..],
                    "route=text",
                    false,
                ),
                (
                    "route=text/",
                    server.url(),
                    &[("route", "text/")][..],
                    "route=text%2F",
                    true,
                ),
                (
                    "route=text",
                    format!("{}?route=text", server.url()),
                    &[][..],
                    "route=text",
                    true,
                ),
            ] {
                let what = format!("list at ?{listed_at}, request at {base_url} {query:?}");
                load_rows(
                    &actor,
                    format!("{}/models?{listed_at}", server.url()),
                    server.url(),
                )
                .await;
                let (sent_query, body) = routed_turn_on(
                    &actor,
                    &server,
                    xai_grok_sampling_types::ApiBackend::Messages,
                    LISTED,
                    base_url.clone(),
                    query,
                )
                .await;
                assert_eq!(sent_query.as_deref(), Some(sent), "{what}");
                for mark in &image_marks {
                    assert_eq!(
                        body.contains(mark.as_str()),
                        !listed_route,
                        "{what}: {body}"
                    );
                }
                assert_eq!(
                    body.contains(IMAGE_OMITTED_NO_VISION),
                    listed_route,
                    "{what}: {body}"
                );
                let body: serde_json::Value = serde_json::from_str(&body).expect("a JSON body");
                assert_eq!(
                    body.get("extra_body"),
                    listed_route
                        .then(|| serde_json::json!({ "reasoning_effort": "high" }))
                        .as_ref(),
                    "{what}: {body:#}"
                );
            }
        })
        .await;
}

/// A row's `apiBaseUrl` is another route than the endpoint that listed its flag, so requests sent there keep their images.
#[tokio::test(flavor = "current_thread")]
async fn a_flag_does_not_follow_the_rows_api_base_url() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let alternate = MockInferenceServer::start()
                .await
                .expect("alternate server");
            let listing = MockInferenceServer::start_with_models(vec![
                xai_grok_test_support::MockModelEntry::new(LISTED)
                    .with_supports_images(false)
                    .with_api_base_url(alternate.url()),
            ])
            .await
            .expect("listing server");
            let (actor, _) = actor_on(&listing).await;
            seed_history(&actor, &[USER_IMAGE]);
            load_listing(&actor, &listing, &listing).await;

            switch_to(&actor, &alternate, LISTED).await;
            send(&actor, build(&actor, "req-api-base-url").await).await;
            switch_to(&actor, &listing, LISTED).await;
            send(&actor, build(&actor, "req-listing-endpoint").await).await;

            let alternate_bodies = turn_bodies(&alternate);
            assert_eq!(
                alternate_bodies.len(),
                1,
                "one request: {alternate_bodies:?}"
            );
            assert_images(&alternate_bodies[0], "the row's apiBaseUrl");
            let listing_bodies = turn_bodies(&listing);
            assert_eq!(listing_bodies.len(), 1, "one request: {listing_bodies:?}");
            assert_no_image(&listing_bodies[0], "the endpoint that listed the flag");
        })
        .await;
}

/// A list request that redirects to another host gets that host's rows; their flags say nothing of the endpoint
/// requests go to, so images go there unchanged.
#[tokio::test(flavor = "current_thread")]
async fn a_flag_from_a_redirected_listing_leaves_images_in() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let elsewhere = MockInferenceServer::start_with_models(vec![
                xai_grok_test_support::MockModelEntry::new(LISTED).with_supports_images(false),
            ])
            .await
            .expect("other host");
            let inference = MockInferenceServer::start()
                .await
                .expect("inference server");
            let mut redirect = ScriptedResponse::text(302, "");
            redirect
                .headers
                .push(("location".to_owned(), format!("{}/models", elsewhere.url())));
            inference.enqueue_response("/v1/models", redirect);
            let (actor, _) = actor_on(&inference).await;
            seed_history(&actor, &[USER_IMAGE]);

            send_after_listing(&actor, &inference, &inference, "req-redirected-listing").await;

            assert_eq!(
                elsewhere.request_count_for("/v1/models"),
                1,
                "the other host served the list"
            );
            let bodies = turn_bodies(&inference);
            assert_eq!(bodies.len(), 1, "one request: {bodies:?}");
            assert_images(&bodies[0], "a list served by another host");
        })
        .await;
}
