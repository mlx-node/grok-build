//! A call approved for one MCP server never reaches another. While the call's permission prompt is open, the client's
//! `x.ai/session/update_mcp_servers` drops the server so the agent file's server of that name loads, or replaces it
//! with its own new entry, or drops it while the agent file holds an equal copy: each time the call is not sent and
//! its result says the server changed. An update that leaves the server as it was lets the call through.
//! Its own binary: the agent's home resolves once per process.

mod acp_harness;
mod fake_mcp;

use std::cell::RefCell;
use std::rc::Rc;

use acp_harness::{
    RPC_TIMEOUT, allow_once, connect_and_auth, ext_method, prompt_turn, run_agent_test,
};
use fake_mcp::spawn_fake_mcp;
use serde_json::{Value, json};
use tokio::sync::Notify;
use xai_acp_lib::acp::{self as acp, Agent as _};
use xai_grok_test_support::{Conversation, MockInferenceServer, ev_completed, ev_function_call};

const CHANGED: &str = "changed after this call was approved";

/// Holds each permission prompt open until the test releases it, then allows it; records `x.ai/mcp_initialized`.
#[derive(Clone, Default)]
struct HeldPrompts {
    opened: Rc<Notify>,
    release: Rc<Notify>,
    /// The session of each `x.ai/mcp_initialized`.
    initialized: Rc<RefCell<Vec<String>>>,
    changed: Rc<Notify>,
}

#[async_trait::async_trait(?Send)]
impl acp::Client for HeldPrompts {
    async fn request_permission(
        &self,
        args: acp::RequestPermissionRequest,
    ) -> acp::Result<acp::RequestPermissionResponse> {
        self.opened.notify_one();
        self.release.notified().await;
        Ok(acp::RequestPermissionResponse::new(allow_once(&args)))
    }

    async fn session_notification(&self, _args: acp::SessionNotification) -> acp::Result<()> {
        Ok(())
    }

    async fn ext_notification(&self, args: acp::ExtNotification) -> acp::Result<()> {
        if args.method.as_ref() != "x.ai/mcp_initialized" {
            return Ok(());
        }
        let Ok(params) = serde_json::from_str::<Value>(args.params.get()) else {
            return Ok(());
        };
        if let Some(session) = params["sessionId"].as_str() {
            self.initialized.borrow_mut().push(session.to_owned());
            self.changed.notify_waiters();
        }
        Ok(())
    }
}

impl HeldPrompts {
    /// Waits until `session` has finished MCP init `count` times.
    async fn wait_initialized(&self, session: &acp::SessionId, count: usize) {
        let seen = || {
            self.initialized
                .borrow()
                .iter()
                .filter(|owner| **owner == *session.0)
                .count()
        };
        tokio::time::timeout(RPC_TIMEOUT, async {
            loop {
                let changed = self.changed.notified();
                if seen() >= count {
                    return;
                }
                changed.await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("MCP init finished {count} times: {}", seen()));
    }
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

fn browser(url: &str) -> acp::McpServer {
    acp::McpServer::Http(acp::McpServerHttp::new("mlx_browser", url))
}

async fn session(
    conn: &acp::ClientSideConnection,
    cwd: &std::path::Path,
    url: &str,
    profile: Option<&str>,
) -> acp::SessionId {
    let mut meta = json!({"modelId": "test-model"});
    if let Some(profile) = profile {
        meta["agentProfile"] = json!(profile);
    }
    tokio::time::timeout(
        RPC_TIMEOUT,
        conn.new_session(
            acp::NewSessionRequest::new(cwd.to_path_buf())
                .mcp_servers(vec![browser(url)])
                .meta(meta.as_object().cloned()),
        ),
    )
    .await
    .expect("session/new timed out")
    .expect("session/new failed")
    .session_id
}

/// A `use_tool` call of `mlx_browser__echo` named `call_id`, then a closing reply.
fn echo_turn(n: usize, call_id: &str) -> Conversation {
    Conversation::nth(n)
        .scripted_events(vec![
            ev_function_call(
                call_id,
                "use_tool",
                &json!({"tool_name": "mlx_browser__echo", "tool_input": {"q": call_id}})
                    .to_string(),
            ),
            ev_completed(&format!("resp_{call_id}")),
        ])
        .reply("done")
}

/// Runs a turn whose one call waits on its prompt while `update` replaces the session's MCP servers. With
/// `restarts`, the prompt stays open until the new servers are connected and their tools listed.
async fn update_during_prompt(
    conn: &acp::ClientSideConnection,
    client: &HeldPrompts,
    session: &acp::SessionId,
    update: Vec<acp::McpServer>,
    restarts: bool,
) {
    let swap = async {
        tokio::time::timeout(RPC_TIMEOUT, client.opened.notified())
            .await
            .expect("the call asks for permission");
        ext_method(
            conn,
            "x.ai/session/update_mcp_servers",
            json!({"sessionId": session.0, "mcpServers": update}),
        )
        .await;
        if restarts {
            client.wait_initialized(session, 2).await;
        }
        client.release.notify_one();
    };
    tokio::join!(prompt_turn(conn, session, "echo on the browser"), swap);
}

/// Whether a model request carries `call_id` with the result that says its server changed.
fn refused(server: &MockInferenceServer, call_id: &str) -> bool {
    server
        .requests()
        .into_iter()
        .filter_map(|request| request.body)
        .map(|body| body.to_string())
        .any(|body| body.contains(call_id) && body.contains(CHANGED))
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
fn a_call_approved_for_one_server_never_reaches_another() {
    let (client_url, client_calls) = spawn_fake_mcp();
    let (file_url, file_calls) = spawn_fake_mcp();
    let (new_url, new_calls) = spawn_fake_mcp();
    let (other_url, other_calls) = spawn_fake_mcp();
    run_agent_test(|cwd, server| async move {
        write_profile("file-browser", &[("mlx_browser", &file_url)]);
        write_profile("equal-browser", &[("mlx_browser", &client_url)]);
        server.set_conversations([
            echo_turn(1, "call_removed"),
            echo_turn(2, "call_replaced"),
            echo_turn(3, "call_equal_copy"),
            echo_turn(4, "call_kept"),
        ]);
        let client = HeldPrompts::default();
        let (conn, _init) = connect_and_auth(client.clone(), "test-client").await;

        let removed = session(&conn, &cwd, &client_url, Some("file-browser")).await;
        update_during_prompt(&conn, &client, &removed, vec![], true).await;
        let replaced = session(&conn, &cwd, &client_url, None).await;
        update_during_prompt(&conn, &client, &replaced, vec![browser(&new_url)], true).await;
        let equal_copy = session(&conn, &cwd, &client_url, Some("equal-browser")).await;
        update_during_prompt(&conn, &client, &equal_copy, vec![], false).await;
        let kept = session(&conn, &cwd, &client_url, None).await;
        update_during_prompt(
            &conn,
            &client,
            &kept,
            vec![
                browser(&client_url),
                acp::McpServer::Http(acp::McpServerHttp::new("other", &other_url)),
            ],
            true,
        )
        .await;

        assert!(
            server.script_violations().is_empty(),
            "{:?}\n{}",
            server.script_violations(),
            server.request_log_summary()
        );
        assert_eq!(
            (
                queries(&client_calls),
                queries(&file_calls),
                queries(&new_calls),
                queries(&other_calls)
            ),
            (vec!["call_kept".to_owned()], vec![], vec![], vec![]),
            "(the client's first server, the agent file's server, the client's new server, an unrelated server)"
        );
        for call in ["call_removed", "call_replaced", "call_equal_copy"] {
            assert!(
                refused(&server, call),
                "{call}'s result says its server changed\n{}",
                server.request_log_summary()
            );
        }
        assert!(!refused(&server, "call_kept"));
    });
}
