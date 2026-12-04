//! `x.ai/mcp/delete` when the config write lands and the credential store write does not.

use xai_acp_lib::acp;
use xai_grok_test_support::EnvGuard;

use super::{build_minimal_agent_for_tests, make_test_handle};
use crate::session::SessionCommand;
use crate::util::config::{removed_server_with_an_unwritable_store, restore_writable};

/// The server is gone from the config, so the running session must stop it even though its
/// sign-ins could not be removed; that failure is still reported to the client.
#[tokio::test]
#[serial_test::serial]
async fn a_removed_server_is_torn_down_when_its_sign_ins_cannot_be_removed() {
    use acp::Agent as _;

    let home = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", home.path());
    let (outside, _store) = removed_server_with_an_unwritable_store(home.path());
    let _writable = restore_writable(home.path());

    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("mcp-delete-sid");
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut handle = make_test_handle("test-model", false, None);
    handle.cmd_tx = cmd_tx;
    agent.insert_resident(&sid, handle);
    let toggles = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = toggles.clone();
    let session = tokio::spawn(async move {
        while let Some(command) = cmd_rx.recv().await {
            if let SessionCommand::ToggleMcpServer {
                server_name,
                enabled,
                respond_to,
                ..
            } = command
            {
                seen.lock().unwrap().push((server_name, enabled));
                let _ = respond_to.send(Ok(()));
            }
        }
    });

    let params = serde_json::json!({ "session_id": sid.0.as_ref(), "server_name": "svc" });
    let result = agent
        .ext_method(acp::ExtRequest::new(
            "x.ai/mcp/delete",
            std::sync::Arc::from(serde_json::value::to_raw_value(&params).unwrap()),
        ))
        .await;
    session.abort();

    let err = result.expect_err("the sign-in failure must reach the client");
    let detail = err.data.as_ref().and_then(|d| d.as_str()).unwrap_or("");
    assert!(
        detail.starts_with("MCP server 'svc' was removed, but its sign-ins could not be removed: "),
        "{err:?}"
    );
    assert_eq!(
        *toggles.lock().unwrap(),
        vec![("svc".to_string(), false)],
        "the running session must stop the removed server"
    );
    let body = std::fs::read_to_string(&outside).unwrap();
    assert!(!body.contains("[mcp_servers.svc]"), "{body}");
}

const SVC_SIGN_IN: &str = "svc:https://svc.example/mcp";
const KEEP_SIGN_IN: &str = "keep:https://keep.example/mcp";

/// A user config without `svc`, and a store that still holds the sign-ins of `svc` and `keep`:
/// what a delete leaves when its config write lands and its store write does not.
fn leftover_sign_in(home: &std::path::Path) -> std::path::PathBuf {
    std::fs::write(
        home.join("config.toml"),
        "[mcp_servers.keep]\nurl = \"https://keep.example/mcp\"\n",
    )
    .unwrap();
    let store = home.join("credentials.json");
    std::fs::write(
        &store,
        format!(
            "{{\"oauth\": {{\"{SVC_SIGN_IN}\": {{\"client_id\": \"s\"}}, \"{KEEP_SIGN_IN}\": \
             {{\"client_id\": \"k\"}}}}}}"
        ),
    )
    .unwrap();
    store
}

/// `x.ai/mcp/delete` of `svc` from a session that runs `configs` in `cwd`. The session answers
/// status requests and fails the test if asked to stop a server.
async fn delete_svc(
    configs: Vec<acp::McpServer>,
    cwd: &std::path::Path,
) -> Result<serde_json::Value, acp::Error> {
    use acp::Agent as _;

    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("mcp-delete-leftover-sid");
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut handle = make_test_handle("test-model", false, None);
    handle.cmd_tx = cmd_tx;
    handle.info.cwd = cwd.display().to_string();
    agent.insert_resident(&sid, handle);
    let session = tokio::spawn(async move {
        while let Some(command) = cmd_rx.recv().await {
            match command {
                SessionCommand::GetMcpStatus { respond_to } => {
                    let _ = respond_to.send(crate::extensions::mcp::McpStatusSnapshot {
                        configs: configs.clone(),
                        ..Default::default()
                    });
                }
                SessionCommand::ToggleMcpServer { server_name, .. } => {
                    panic!("no server to stop, asked to stop {server_name}")
                }
                _ => {}
            }
        }
    });

    let params = serde_json::json!({ "session_id": sid.0.as_ref(), "server_name": "svc" });
    let result = agent
        .ext_method(acp::ExtRequest::new(
            "x.ai/mcp/delete",
            std::sync::Arc::from(serde_json::value::to_raw_value(&params).unwrap()),
        ))
        .await;
    session.abort();
    result.map(|response| serde_json::from_str(response.0.get()).unwrap())
}

/// The retry of a delete whose store write failed finds no config entry, and still removes the
/// sign-ins the first attempt left; other servers keep theirs.
#[tokio::test]
#[serial_test::serial]
async fn a_retried_delete_drops_the_sign_ins_its_first_attempt_left() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", home.path());
    let store = leftover_sign_in(home.path());

    let response = delete_svc(vec![], cwd.path())
        .await
        .expect("leftover sign-ins are removed");
    assert_eq!(response, serde_json::json!({ "result": { "ok": true } }));
    let stored = std::fs::read_to_string(&store).unwrap();
    assert!(!stored.contains(SVC_SIGN_IN), "{stored}");
    assert!(stored.contains(KEEP_SIGN_IN), "{stored}");

    let err = delete_svc(vec![], cwd.path())
        .await
        .expect_err("nothing is left to delete");
    let detail = err.data.as_ref().and_then(|d| d.as_str()).unwrap_or("");
    assert!(detail.contains("server 'svc' not found"), "{err:?}");
}

/// A server of the same name that the session runs (here a client-sent one) or a project config
/// defines keeps its sign-in.
#[tokio::test]
#[serial_test::serial]
async fn a_delete_keeps_the_sign_ins_of_a_server_still_defined_elsewhere() {
    let home = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", home.path());
    let store = leftover_sign_in(home.path());

    let cwd = tempfile::tempdir().unwrap();
    let running = acp::McpServer::Http(acp::McpServerHttp::new(
        "svc".to_string(),
        "https://svc.example/mcp".to_string(),
    ));
    let err = delete_svc(vec![running], cwd.path())
        .await
        .expect_err("the session still runs svc");
    let detail = err.data.as_ref().and_then(|d| d.as_str()).unwrap_or("");
    assert!(detail.contains("server 'svc' not found"), "{err:?}");
    assert!(
        std::fs::read_to_string(&store)
            .unwrap()
            .contains(SVC_SIGN_IN)
    );

    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".mlx-agent")).unwrap();
    std::fs::write(
        project.path().join(".mlx-agent").join("config.toml"),
        "[mcp_servers.svc]\nurl = \"https://svc.example/mcp\"\nenabled = false\n",
    )
    .unwrap();
    delete_svc(vec![], project.path())
        .await
        .expect_err("a project config still defines svc");
    assert!(
        std::fs::read_to_string(&store)
            .unwrap()
            .contains(SVC_SIGN_IN)
    );
}
