//! `x.ai/mcp/auth_status` tells the client what the credential store did, each once per agent
//! process.

use xai_acp_lib::acp;
use xai_grok_test_support::EnvGuard;

use super::{build_minimal_agent_for_tests, make_test_handle};

async fn auth_status(agent: &crate::agent::MvpAgent, sid: &acp::SessionId) -> serde_json::Value {
    use acp::Agent as _;

    let params = serde_json::json!({ "session_id": sid.0.as_ref() });
    let response = agent
        .ext_method(acp::ExtRequest::new(
            "x.ai/mcp/auth_status",
            std::sync::Arc::from(serde_json::value::to_raw_value(&params).unwrap()),
        ))
        .await
        .expect("auth status");
    let wire: serde_json::Value = serde_json::from_str(response.0.get()).unwrap();
    wire["result"].clone()
}

/// The first store open deleted a linked old OAuth file: the reset and the plaintext copy the
/// link leaves reach the client on its next ask, and only then.
#[tokio::test]
#[serial_test::serial]
async fn auth_status_sends_the_store_notices_once() {
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set("GROK_HOME", home.path());
    let _store = EnvGuard::set(xai_grok_secrets::STORE_ENV, "file");
    let target = outside.path().join("old-sign-ins.json");
    std::fs::write(&target, "{}").unwrap();
    std::os::unix::fs::symlink(
        &target,
        home.path().join(xai_grok_secrets::LEGACY_OAUTH_FILE),
    )
    .unwrap();
    xai_grok_secrets::open_default().unwrap();

    let agent = build_minimal_agent_for_tests();
    let sid = acp::SessionId::new("mcp-auth-status-sid");
    agent.insert_resident(&sid, make_test_handle("test-model", false, None));

    let first = auth_status(&agent, &sid).await;
    let copy = format!(
        "A plaintext copy of your MCP sign-ins remains at {}; delete it.",
        dunce::canonicalize(&target).unwrap().display()
    );
    assert_eq!(
        first["notices"],
        serde_json::json!([xai_grok_secrets::LEGACY_RESET_NOTICE, copy]),
        "{first}"
    );

    let again = auth_status(&agent, &sid).await;
    assert!(again.get("notices").is_none(), "told once: {again}");
}
