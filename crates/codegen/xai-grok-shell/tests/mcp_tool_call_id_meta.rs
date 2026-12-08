//! Every MCP `tools/call` names, in `_meta["x.ai/toolCallId"]`, the ACP tool call it runs for: the id the client saw in
//! `session/update` and in `session/request_permission`. This holds through `use_tool`, without a prompt in bypass mode,
//! and for a subagent that shares the parent's MCP client, which sends its own call's id. A streamed Chat Completions
//! call with no id gets one before the client first sees it; the model requests keep the provider's id.
//! Its own binary: the agent's home resolves once per process.

mod acp_harness;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use acp_harness::{
    RPC_TIMEOUT, allow_once, connect_and_auth, prompt_turn, run_agent_test_with_models,
};
use serde_json::{Value, json};
use xai_acp_lib::acp::{self as acp, Agent as _};
use xai_grok_test_support::scripted::SseEvent;
use xai_grok_test_support::{
    Conversation, InferenceEndpoint, InferenceRequestMatcher, MockModelEntry, MockToolCall,
    ScriptedResponse, Tool, ev_completed, ev_function_call,
};

const PARENT_CALL: &str = "call_use_parent";
const BYPASS_CALL: &str = "call_use_bypass";
const HELPER_CALL: &str = "call_use_helper";

/// The `params` of every `tools/call` the fake MCP server got.
type Calls = Arc<parking_lot::Mutex<Vec<Value>>>;

/// One `fake` MCP server over streamable HTTP with an `echo` tool, on its own thread so the agent's blocking MCP init
/// cannot starve it. Returns its URL and the calls it records.
fn spawn_fake_mcp() -> (String, Calls) {
    let calls = Calls::default();
    let recorded = Arc::clone(&calls);
    let (url_tx, url_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("fake MCP runtime");
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind fake MCP");
            let addr = listener.local_addr().expect("fake MCP addr");
            let app = axum::Router::new()
                .route("/mcp", axum::routing::get(fake_mcp_get).post(fake_mcp_post))
                .with_state(recorded);
            url_tx
                .send(format!("http://{addr}/mcp"))
                .expect("send fake MCP url");
            axum::serve(listener, app).await.expect("serve fake MCP");
        });
    });
    (url_rx.recv().expect("fake MCP url"), calls)
}

async fn fake_mcp_post(
    axum::extract::State(calls): axum::extract::State<Calls>,
    axum::Json(req): axum::Json<Value>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let params = req.get("params").cloned().unwrap_or(Value::Null);
    let result = |result: Value| axum::Json(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    match req.get("method").and_then(Value::as_str) {
        Some("initialize") => (
            [("mcp-session-id", "fake-session")],
            result(json!({
                "protocolVersion": params.get("protocolVersion").cloned().unwrap_or(Value::Null),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake", "version": "0.0.0"},
            })),
        )
            .into_response(),
        Some("server/discover") => axum::Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32601, "message": "Method not found"},
        }))
        .into_response(),
        Some("tools/list") => result(json!({"tools": [{
            "name": "echo",
            "description": "Echo the input back.",
            "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}},
        }]}))
        .into_response(),
        Some("tools/call") => {
            calls.lock().push(params);
            result(json!({"content": [{"type": "text", "text": "echoed"}], "isError": false}))
                .into_response()
        }
        _ => axum::http::StatusCode::ACCEPTED.into_response(),
    }
}

async fn fake_mcp_get() -> axum::response::Response {
    use axum::response::IntoResponse;
    let body =
        axum::body::Body::from_stream(futures::stream::pending::<Result<String, std::io::Error>>());
    (
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        body,
    )
        .into_response()
}

/// Allows every prompt and records the tool call ids the agent shows the client.
#[derive(Clone, Default)]
struct Recorder {
    /// `toolCall.toolCallId` of each `session/request_permission`.
    permissions: Rc<RefCell<Vec<String>>>,
    /// The id of each `tool_call` / `tool_call_update` in `session/update`.
    updates: Rc<RefCell<Vec<String>>>,
}

#[async_trait::async_trait(?Send)]
impl acp::Client for Recorder {
    async fn request_permission(
        &self,
        args: acp::RequestPermissionRequest,
    ) -> acp::Result<acp::RequestPermissionResponse> {
        self.permissions
            .borrow_mut()
            .push(args.tool_call.tool_call_id.0.to_string());
        Ok(acp::RequestPermissionResponse::new(allow_once(&args)))
    }

    async fn session_notification(&self, args: acp::SessionNotification) -> acp::Result<()> {
        let id = match args.update {
            acp::SessionUpdate::ToolCall(call) => call.tool_call_id,
            acp::SessionUpdate::ToolCallUpdate(update) => update.tool_call_id,
            _ => return Ok(()),
        };
        self.updates.borrow_mut().push(id.0.to_string());
        Ok(())
    }
}

/// A `use_tool` call of `fake__echo` with `call_id`, as the model's whole reply.
fn use_echo(call_id: &str, q: &str) -> Vec<xai_grok_test_support::ModelEvent> {
    vec![
        ev_function_call(
            call_id,
            "use_tool",
            &json!({"tool_name": "fake__echo", "tool_input": {"q": q}}).to_string(),
        ),
        ev_completed(&format!("resp_{call_id}")),
    ]
}

/// A Chat Completions stream whose one `use_tool` call of `fake__echo` never names an id.
fn use_echo_with_no_id() -> ScriptedResponse {
    let chunk = |delta: Value, finish_reason: Value| {
        SseEvent::data(
            json!({
                "id": "chatcmpl-no-id",
                "object": "chat.completion.chunk",
                "created": 1,
                "model": "test-model",
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
            })
            .to_string(),
        )
    };
    ScriptedResponse::sse(vec![
        chunk(
            json!({"role": "assistant", "tool_calls": [{
                "index": 0,
                "type": "function",
                "function": {
                    "name": "use_tool",
                    "arguments": json!({"tool_name": "fake__echo", "tool_input": {"q": "no id"}})
                        .to_string(),
                },
            }]}),
            Value::Null,
        ),
        chunk(json!({}), json!("tool_calls")),
        SseEvent::data("[DONE]"),
    ])
}

async fn session_with_fake_mcp(
    conn: &acp::ClientSideConnection,
    cwd: &std::path::Path,
    url: &str,
    meta: Value,
) -> acp::SessionId {
    tokio::time::timeout(
        RPC_TIMEOUT,
        conn.new_session(
            acp::NewSessionRequest::new(cwd.to_path_buf())
                .mcp_servers(vec![acp::McpServer::Http(acp::McpServerHttp::new(
                    "fake", url,
                ))])
                .meta(meta.as_object().cloned()),
        ),
    )
    .await
    .expect("session/new timed out")
    .expect("session/new failed")
    .session_id
}

#[test]
fn every_tools_call_names_the_acp_tool_call_it_runs_for() {
    let (url, calls) = spawn_fake_mcp();
    run_agent_test_with_models(
        vec![MockModelEntry::new("test-model")],
        |cwd, server| async move {
            server.set_conversations([
                Conversation::nth(1)
                    .scripted_events(use_echo(PARENT_CALL, "parent"))
                    .calls([MockToolCall::new(
                        Tool::Task,
                        json!({
                            "description": "helper",
                            "prompt": "Echo once.",
                            "subagent_type": "general-purpose",
                            "background": false,
                        }),
                    )])
                    .reply("parent done"),
                Conversation::nth(2)
                    .scripted_events(use_echo(HELPER_CALL, "helper"))
                    .reply("helper done"),
                Conversation::nth(3)
                    .scripted_events(use_echo(BYPASS_CALL, "bypass"))
                    .reply("bypass done"),
            ]);
            let recorder = Recorder::default();
            let (conn, _init) = connect_and_auth(recorder.clone(), "test-client").await;

            let asking =
                session_with_fake_mcp(&conn, &cwd, &url, json!({"modelId": "test-model"})).await;
            prompt_turn(&conn, &asking, "echo, then ask a helper to echo").await;
            let bypass = session_with_fake_mcp(
                &conn,
                &cwd,
                &url,
                json!({"modelId": "test-model", "yoloMode": true}),
            )
            .await;
            prompt_turn(&conn, &bypass, "echo").await;
            let _no_id = server.expect_response(
                "use-tool-with-no-id",
                InferenceRequestMatcher::foreground(InferenceEndpoint::ChatCompletions),
                use_echo_with_no_id(),
            );
            let no_id =
                session_with_fake_mcp(&conn, &cwd, &url, json!({"modelId": "test-model"})).await;
            prompt_turn(&conn, &no_id, "echo with no id").await;

            assert!(
                server.script_violations().is_empty(),
                "{:?}\n{}",
                server.script_violations(),
                server.request_log_summary()
            );
            let sent: Vec<Value> = calls
                .lock()
                .iter()
                .map(|params| {
                    params
                        .pointer("/_meta/x.ai~1toolCallId")
                        .cloned()
                        .unwrap_or(Value::Null)
                })
                .collect();
            assert_eq!(
                sent[..3],
                [json!(PARENT_CALL), json!(HELPER_CALL), json!(BYPASS_CALL)],
                "each tools/call names its own ACP tool call: {:?}",
                calls.lock()
            );
            assert_eq!(sent.len(), 4, "{:?}", calls.lock());
            let no_id_call = sent[3]
                .as_str()
                .filter(|id| !id.is_empty())
                .expect("a call the stream named no id still names a tool call")
                .to_owned();
            for params in calls.lock().iter() {
                assert!(
                    params.pointer("/_meta/progressToken").is_some(),
                    "the client's own _meta keys stay: {params}"
                );
            }
            let permissions = recorder.permissions.borrow().clone();
            let updates = recorder.updates.borrow().clone();
            for id in [PARENT_CALL, HELPER_CALL, BYPASS_CALL] {
                assert!(
                    updates.iter().any(|seen| seen == id),
                    "{id} is the id of a tool_call update: {updates:?}"
                );
            }
            assert!(
                permissions.iter().any(|seen| seen == PARENT_CALL),
                "the asking session's prompt names the call: {permissions:?}"
            );
            assert!(
                !permissions.iter().any(|seen| seen == BYPASS_CALL),
                "bypass mode sends no prompt: {permissions:?}"
            );
            assert!(
                permissions.contains(&no_id_call) && updates.contains(&no_id_call),
                "the prompt and the tool_call update name {no_id_call}: {permissions:?} {updates:?}"
            );
            assert!(
                !permissions.iter().chain(&updates).any(String::is_empty),
                "no empty id reaches the client: {permissions:?} {updates:?}"
            );
            let follow_up = server
                .requests()
                .into_iter()
                .filter(|r| r.path == "/v1/chat/completions")
                .filter_map(|r| r.body)
                .find(|body| {
                    body.to_string().contains("no id") && body.to_string().contains("echoed")
                })
                .expect("the turn sends the tool result back");
            let messages = follow_up["messages"].as_array().expect("messages");
            let call_ids: Vec<&Value> = messages
                .iter()
                .filter_map(|m| m["tool_calls"].as_array())
                .flatten()
                .map(|call| &call["id"])
                .collect();
            let result_ids: Vec<&Value> = messages
                .iter()
                .filter(|m| m["role"] == "tool")
                .map(|m| &m["tool_call_id"])
                .collect();
            assert_eq!(
                (call_ids, result_ids),
                (vec![&json!("")], vec![&json!("")]),
                "the model request keeps the provider's (absent) id on both sides: {follow_up}"
            );
        },
    );
}
