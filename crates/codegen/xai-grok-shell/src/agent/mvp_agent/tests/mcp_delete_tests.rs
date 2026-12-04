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
