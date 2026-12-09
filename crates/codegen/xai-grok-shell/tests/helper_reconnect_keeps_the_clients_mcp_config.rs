//! A helper that starts its own client for the client's server while the parent reconnects it builds that client with
//! the `_meta.mcpConfig` the client sent for the server, as the parent's own client is built: its handshake timeout and
//! its image setting.
//! Its own binary: the agent's home resolves once per process, and its `config.toml` sets the MCP handshake timeout.

mod acp_harness;
mod fake_mcp;

use acp_harness::{
    AutoApproveClient, RPC_TIMEOUT, connect_and_auth, ext_method, prompt_turn, run_agent_test,
};
use fake_mcp::{spawn_fake_mcp, spawn_fake_mcp_gated_slow_image};
use serde_json::{Value, json};
use xai_acp_lib::acp::{self as acp, Agent as _};
use xai_grok_test_support::{
    Conversation, MockToolCall, ModelEvent, Tool, ev_completed, ev_function_call,
};

const HELPER: &str = "browser-helper";

/// Longer than the `config.toml` handshake timeout, shorter than the client's.
const SLOW_HANDSHAKE: std::time::Duration = std::time::Duration::from_secs(2);
/// How long the helper's first answer waits, so its call runs after its handshake ends.
const HELPER_STALL: std::time::Duration = std::time::Duration::from_secs(3);

fn echo(call_id: &str, q: &str) -> ModelEvent {
    ev_function_call(
        call_id,
        "use_tool",
        &json!({"tool_name": "mlx_browser__echo", "tool_input": {"q": q}}).to_string(),
    )
}

#[test]
fn a_helper_reconnecting_the_clients_server_keeps_the_clients_mcp_config() {
    let (first_url, _first_calls) = spawn_fake_mcp();
    let (next_url, next_calls, gate) = spawn_fake_mcp_gated_slow_image(SLOW_HANDSHAKE, true);
    let (own_url, own_calls) = spawn_fake_mcp();
    run_agent_test(|cwd, server| async move {
        let grok_home = std::env::var("GROK_HOME").expect("the harness sets GROK_HOME");
        std::fs::write(
            std::path::Path::new(&grok_home).join("config.toml"),
            "[mcp]\nstartup_timeout_sec = 1\n",
        )
        .expect("write config.toml");
        let agents = std::path::Path::new(&grok_home).join("agents");
        std::fs::create_dir_all(&agents).expect("agents dir");
        std::fs::write(
            agents.join(format!("{HELPER}.md")),
            format!(
                "---\nname: {HELPER}\ndescription: a helper that names the browser\nmcpInheritance: all\n\
                 mcpServers:\n  - mlx_browser: {{type: http, url: \"{own_url}\"}}\n---\nYou are a test helper.\n"
            ),
        )
        .expect("write helper");
        server.set_keep_requests(true);
        server.set_conversations([
            Conversation::nth(1)
                .calls([MockToolCall::new(
                    Tool::Task,
                    json!({
                        "description": "helper",
                        "prompt": "Echo once.",
                        "subagent_type": HELPER,
                        "background": false,
                    }),
                )])
                .reply("parent done"),
            Conversation::nth(2)
                .stall(HELPER_STALL)
                .scripted_events(vec![
                    echo("call_reconnecting", "while the parent reconnects"),
                    ev_completed("resp_reconnecting"),
                ])
                .reply("helper done"),
        ]);
        let (conn, _init) = connect_and_auth(AutoApproveClient, "test-client").await;

        let session = tokio::time::timeout(
            RPC_TIMEOUT,
            conn.new_session(
                acp::NewSessionRequest::new(cwd.to_path_buf())
                    .mcp_servers(vec![acp::McpServer::Http(acp::McpServerHttp::new(
                        "mlx_browser",
                        &first_url,
                    ))])
                    .meta(
                        json!({
                            "modelId": "test-model",
                            "mcpConfig": {"mlx_browser": {
                                "startupTimeoutMs": 20_000,
                                "exposeImageBase64": true,
                            }},
                        })
                        .as_object()
                        .cloned(),
                    ),
            ),
        )
        .await
        .expect("session/new timed out")
        .expect("session/new failed")
        .session_id;
        let update = ext_method(
            &conn,
            "x.ai/session/update_mcp_servers",
            json!({
                "sessionId": session.0,
                "mcpServers": [acp::McpServer::Http(acp::McpServerHttp::new(
                    "mlx_browser",
                    &next_url,
                ))],
            }),
        );
        let helper_while_reconnecting = async {
            tokio::time::timeout(RPC_TIMEOUT, gate.reached())
                .await
                .expect("the parent never reconnected the client's server");
            prompt_turn(&conn, &session, "ask the helper to echo").await;
            gate.release();
        };
        futures::join!(update, helper_while_reconnecting);

        assert!(
            server.script_violations().is_empty(),
            "{:?}\n{}",
            server.script_violations(),
            server.request_log_summary()
        );
        let calls: Vec<Value> = next_calls.lock().clone();
        assert_eq!(
            (
                calls
                    .iter()
                    .map(|params| params.pointer("/arguments/q").cloned())
                    .collect::<Vec<_>>(),
                own_calls.lock().len()
            ),
            (vec![Some(json!("while the parent reconnects"))], 0),
            "(the helper's calls to the client's server after the update, to its agent file's server): its handshake \
             outlasts the config.toml timeout and needs the client's"
        );
        assert!(
            server
                .request_bodies()
                .iter()
                .any(|body| body.to_string().contains("<mcp_image_base64")),
            "the helper's echo result keeps the image's base64, as the client's exposeImageBase64 asks"
        );
    });
}
