//! An MCP server the ACP client supplies in `session/new` keeps its name: an agent profile, or a helper's agent file,
//! that defines a server of the same name does not replace it, so a call to that name still reaches the client's server.
//! A server of a new name in the same agent file still loads. Of two client servers with one name, the last is the
//! one kept, as in the session merge, even when the agent file's server equals the first. A name the client sends
//! stays the client's when vendor admission drops its entry, at `session/new` and at `x.ai/session/update_mcp_servers`.
//! Its own binary: the agent's home resolves once per process.

mod acp_harness;
mod fake_mcp;

use acp_harness::{
    AutoApproveClient, RPC_TIMEOUT, connect_and_auth_with_config, ext_method, prompt_turn,
    run_agent_test,
};
use fake_mcp::spawn_fake_mcp;
use serde_json::{Value, json};
use xai_acp_lib::acp::{self as acp, Agent as _};
use xai_grok_test_support::{Conversation, MockToolCall, Tool, ev_completed, ev_function_call};

const PROFILE: &str = "custom-work";
const FIRST_ENTRY_PROFILE: &str = "first-entry-work";

/// A `use_tool` call of `<tool_name>` with `call_id`.
fn use_tool(call_id: &str, tool_name: &str, q: &str) -> xai_grok_test_support::ModelEvent {
    ev_function_call(
        call_id,
        "use_tool",
        &json!({"tool_name": tool_name, "tool_input": {"q": q}}).to_string(),
    )
}

/// `servers` are `(name, url)` pairs.
fn write_profile(profile: &str, servers: &[(&str, &str)]) {
    let grok_home = std::env::var("GROK_HOME").expect("the harness sets GROK_HOME");
    let agents = std::path::Path::new(&grok_home).join("agents");
    std::fs::create_dir_all(&agents).expect("agents dir");
    let servers: String = servers
        .iter()
        .map(|(name, url)| format!("  - {name}: {{type: http, url: \"{url}\"}}\n"))
        .collect();
    std::fs::write(
        agents.join(format!("{profile}.md")),
        format!(
            "---\nname: {profile}\ndescription: a custom Work profile\nmcpServers:\n{servers}---\n\
             You are a test agent.\n"
        ),
    )
    .expect("write profile");
}

async fn session(
    conn: &acp::ClientSideConnection,
    cwd: &std::path::Path,
    client_browsers: &[&str],
    meta: Value,
) -> acp::SessionId {
    tokio::time::timeout(
        RPC_TIMEOUT,
        conn.new_session(
            acp::NewSessionRequest::new(cwd.to_path_buf())
                .mcp_servers(
                    client_browsers
                        .iter()
                        .map(|url| {
                            acp::McpServer::Http(acp::McpServerHttp::new("mlx_browser", *url))
                        })
                        .collect(),
                )
                .meta(meta.as_object().cloned()),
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
fn an_agent_file_does_not_replace_the_clients_server() {
    let (client_url, client_calls) = spawn_fake_mcp();
    let (copy_url, copy_calls) = spawn_fake_mcp();
    let (extra_url, extra_calls) = spawn_fake_mcp();
    let (first_url, first_calls) = spawn_fake_mcp();
    let (dropped_url, dropped_calls) = spawn_fake_mcp();
    run_agent_test(|cwd, server| async move {
        write_profile(
            PROFILE,
            &[("mlx_browser", &copy_url), ("extra", &extra_url)],
        );
        write_profile(FIRST_ENTRY_PROFILE, &[("mlx_browser", &first_url)]);
        // Cursor MCP compat is off, so vendor admission drops a client server at a URL this file lists.
        std::fs::create_dir_all(cwd.join(".cursor")).expect("cursor dir");
        std::fs::write(
            cwd.join(".cursor").join("mcp.json"),
            json!({"mcpServers": {"vendor_side": {"url": dropped_url}}}).to_string(),
        )
        .expect("write cursor mcp.json");
        server.set_conversations([
            Conversation::nth(1)
                .scripted_events(vec![
                    use_tool("call_profile_browser", "mlx_browser__echo", "profile"),
                    use_tool("call_profile_extra", "extra__echo", "extra"),
                    ev_completed("resp_profile"),
                ])
                .reply("profile done"),
            Conversation::nth(2)
                .calls([MockToolCall::new(
                    Tool::Task,
                    json!({
                        "description": "helper",
                        "prompt": "Echo once.",
                        "subagent_type": PROFILE,
                        "background": false,
                    }),
                )])
                .reply("parent done"),
            Conversation::nth(3)
                .scripted_events(vec![
                    use_tool("call_helper_browser", "mlx_browser__echo", "helper"),
                    ev_completed("resp_helper"),
                ])
                .reply("helper done"),
            Conversation::nth(4)
                .scripted_events(vec![
                    use_tool("call_last_entry", "mlx_browser__echo", "last entry"),
                    ev_completed("resp_last_entry"),
                ])
                .reply("last entry done"),
            Conversation::nth(5)
                .scripted_events(vec![
                    use_tool("call_dropped_new", "mlx_browser__echo", "dropped at new"),
                    use_tool("call_dropped_new_extra", "extra__echo", "extra at new"),
                    ev_completed("resp_dropped_new"),
                ])
                .reply("dropped at new done"),
            Conversation::nth(6)
                .scripted_events(vec![
                    use_tool(
                        "call_dropped_update",
                        "mlx_browser__echo",
                        "dropped at update",
                    ),
                    use_tool(
                        "call_dropped_update_extra",
                        "extra__echo",
                        "extra at update",
                    ),
                    ev_completed("resp_dropped_update"),
                ])
                .reply("dropped at update done"),
        ]);
        let mut config = xai_grok_shell::agent::config::Config::default();
        config.compat.cursor.mcps = Some(false);
        config.compat_resolved.cursor.mcps = false;
        let (conn, _init) =
            connect_and_auth_with_config(AutoApproveClient, "test-client", config).await;

        let profiled = session(
            &conn,
            &cwd,
            &[&client_url],
            json!({"modelId": "test-model", "agentProfile": PROFILE}),
        )
        .await;
        prompt_turn(&conn, &profiled, "echo on both servers").await;
        let parent = session(
            &conn,
            &cwd,
            &[&client_url],
            json!({"modelId": "test-model"}),
        )
        .await;
        prompt_turn(&conn, &parent, "ask the helper to echo").await;
        let two_entries = session(
            &conn,
            &cwd,
            &[&first_url, &client_url],
            json!({"modelId": "test-model", "agentProfile": FIRST_ENTRY_PROFILE}),
        )
        .await;
        prompt_turn(&conn, &two_entries, "echo on the browser").await;
        let dropped_at_new = session(
            &conn,
            &cwd,
            &[&dropped_url],
            json!({"modelId": "test-model", "agentProfile": PROFILE}),
        )
        .await;
        prompt_turn(&conn, &dropped_at_new, "echo on both servers").await;
        let dropped_at_update = session(
            &conn,
            &cwd,
            &[&client_url],
            json!({"modelId": "test-model", "agentProfile": PROFILE}),
        )
        .await;
        ext_method(
            &conn,
            "x.ai/session/update_mcp_servers",
            json!({
                "sessionId": dropped_at_update.0,
                "mcpServers": [acp::McpServer::Http(acp::McpServerHttp::new(
                    "mlx_browser",
                    &dropped_url,
                ))],
            }),
        )
        .await;
        prompt_turn(&conn, &dropped_at_update, "echo on both servers").await;

        assert!(
            server.script_violations().is_empty(),
            "{:?}\n{}",
            server.script_violations(),
            server.request_log_summary()
        );
        assert_eq!(
            (
                queries(&client_calls),
                queries(&copy_calls),
                queries(&extra_calls),
                queries(&first_calls),
                queries(&dropped_calls)
            ),
            (
                vec![
                    "profile".to_owned(),
                    "helper".to_owned(),
                    "last entry".to_owned()
                ],
                vec![],
                vec![
                    "extra".to_owned(),
                    "extra at new".to_owned(),
                    "extra at update".to_owned()
                ],
                vec![],
                vec![]
            ),
            "(client's mlx_browser, the agent file's mlx_browser, the agent file's extra, \
             the client's first mlx_browser entry, the client's mlx_browser admission dropped)"
        );
    });
}
