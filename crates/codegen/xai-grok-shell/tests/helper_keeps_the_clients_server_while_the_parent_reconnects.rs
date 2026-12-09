//! A helper whose agent file names a server the ACP client supplied leaves that name to the client's server: it takes
//! the parent's live client, or, while the parent reconnects that server and has no live client for it, starts its
//! own from the parent's admitted entry, never from its agent file. A helper whose MCP inheritance leaves the server
//! out gets neither.
//! Its own binary: the agent's home resolves once per process.

mod acp_harness;
mod fake_mcp;

use acp_harness::{
    AutoApproveClient, RPC_TIMEOUT, connect_and_auth, ext_method, prompt_turn, run_agent_test,
};
use fake_mcp::{spawn_fake_mcp, spawn_fake_mcp_gated};
use serde_json::{Value, json};
use xai_acp_lib::acp::{self as acp, Agent as _};
use xai_grok_test_support::{
    Conversation, MockToolCall, ModelEvent, Tool, ev_completed, ev_function_call,
};

const HELPER: &str = "browser-helper";
const ISOLATED_HELPER: &str = "isolated-browser-helper";

fn echo(call_id: &str, q: &str) -> ModelEvent {
    ev_function_call(
        call_id,
        "use_tool",
        &json!({"tool_name": "mlx_browser__echo", "tool_input": {"q": q}}).to_string(),
    )
}

fn task(subagent_type: &str) -> MockToolCall {
    MockToolCall::new(
        Tool::Task,
        json!({
            "description": "helper",
            "prompt": "Echo once.",
            "subagent_type": subagent_type,
            "background": false,
        }),
    )
}

/// A helper whose agent file defines its own `mlx_browser` at `url`.
fn write_helper(name: &str, inheritance: &str, url: &str) {
    let grok_home = std::env::var("GROK_HOME").expect("the harness sets GROK_HOME");
    let agents = std::path::Path::new(&grok_home).join("agents");
    std::fs::create_dir_all(&agents).expect("agents dir");
    std::fs::write(
        agents.join(format!("{name}.md")),
        format!(
            "---\nname: {name}\ndescription: a helper that names the browser\nmcpInheritance: {inheritance}\n\
             mcpServers:\n  - mlx_browser: {{type: http, url: \"{url}\"}}\n---\nYou are a test helper.\n"
        ),
    )
    .expect("write helper");
}

/// A session whose client supplies `mlx_browser` at `url`.
async fn session(
    conn: &acp::ClientSideConnection,
    cwd: &std::path::Path,
    url: &str,
) -> acp::SessionId {
    tokio::time::timeout(
        RPC_TIMEOUT,
        conn.new_session(
            acp::NewSessionRequest::new(cwd.to_path_buf())
                .mcp_servers(vec![acp::McpServer::Http(acp::McpServerHttp::new(
                    "mlx_browser",
                    url,
                ))])
                .meta(json!({"modelId": "test-model"}).as_object().cloned()),
        ),
    )
    .await
    .expect("session/new timed out")
    .expect("session/new failed")
    .session_id
}

/// The `q` of each call a server got, in order.
fn queries(calls: &fake_mcp::Calls) -> Vec<String> {
    calls
        .lock()
        .iter()
        .map(|params| {
            params
                .pointer("/arguments/q")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

#[test]
fn a_helper_spawned_while_the_parent_reconnects_the_clients_server_can_call_it() {
    let (first_url, first_calls) = spawn_fake_mcp();
    let (next_url, next_calls, gate) = spawn_fake_mcp_gated();
    let (own_url, own_calls) = spawn_fake_mcp();
    run_agent_test(|cwd, server| async move {
        write_helper(HELPER, "all", &own_url);
        write_helper(ISOLATED_HELPER, "none", &own_url);
        server.set_conversations([
            Conversation::nth(1)
                .calls([task(HELPER)])
                .reply("parent done"),
            Conversation::nth(2)
                .scripted_events(vec![
                    echo("call_reconnecting", "while the parent reconnects"),
                    ev_completed("resp_reconnecting"),
                ])
                .reply("helper done"),
            Conversation::nth(3)
                .calls([task(HELPER)])
                .reply("parent done"),
            Conversation::nth(4)
                .scripted_events(vec![echo("call_live", "live"), ev_completed("resp_live")])
                .reply("helper done"),
            Conversation::nth(5)
                .calls([task(ISOLATED_HELPER)])
                .reply("parent done"),
            Conversation::nth(6)
                .scripted_events(vec![
                    echo("call_isolated", "isolated"),
                    ev_completed("resp_isolated"),
                ])
                .reply("helper done"),
        ]);
        let (conn, _init) = connect_and_auth(AutoApproveClient, "test-client").await;

        let reconnecting = session(&conn, &cwd, &first_url).await;
        let update = ext_method(
            &conn,
            "x.ai/session/update_mcp_servers",
            json!({
                "sessionId": reconnecting.0,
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
            prompt_turn(&conn, &reconnecting, "ask the helper to echo").await;
            gate.release();
        };
        futures::join!(update, helper_while_reconnecting);

        let live = session(&conn, &cwd, &next_url).await;
        prompt_turn(&conn, &live, "ask the helper to echo").await;
        let isolated = session(&conn, &cwd, &next_url).await;
        prompt_turn(&conn, &isolated, "ask the isolated helper to echo").await;

        assert!(
            server.script_violations().is_empty(),
            "{:?}\n{}",
            server.script_violations(),
            server.request_log_summary()
        );
        assert_eq!(
            (
                queries(&first_calls),
                queries(&next_calls),
                queries(&own_calls),
                gate.initializes()
            ),
            (
                vec![],
                vec!["while the parent reconnects".to_owned(), "live".to_owned()],
                vec![],
                4
            ),
            "(the client's server before the update, the client's server after it, the helpers' own server, \
             handshakes with the server after the update: the reconnecting parent, its helper, the two later parents)"
        );
    });
}
