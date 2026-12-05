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
    assert!(
        detail.ends_with("`mlx agent mcp remove svc --leftover-sign-ins`"),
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

/// Sign-ins are keyed by name for the whole agent home, so a delete that finds no entry must not
/// touch them: another project's server of that name may own them.
#[tokio::test]
#[serial_test::serial]
async fn a_delete_of_a_name_no_config_defines_leaves_the_store_alone() {
    use acp::Agent as _;

    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", home.path());
    let store = leftover_sign_in(home.path());
    let before = std::fs::read(&store).unwrap();

    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("mcp-delete-leftover-sid");
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut handle = make_test_handle("test-model", false, None);
    handle.cmd_tx = cmd_tx;
    handle.info.cwd = cwd.path().display().to_string();
    agent.insert_resident(&sid, handle);
    let session = tokio::spawn(async move {
        while let Some(command) = cmd_rx.recv().await {
            if let SessionCommand::ToggleMcpServer { server_name, .. } = command {
                panic!("no server to stop, asked to stop {server_name}")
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

    let err = result.expect_err("no config defines svc");
    let detail = err.data.as_ref().and_then(|d| d.as_str()).unwrap_or("");
    assert!(detail.contains("server 'svc' not found"), "{err:?}");
    assert_eq!(std::fs::read(&store).unwrap(), before);
}
