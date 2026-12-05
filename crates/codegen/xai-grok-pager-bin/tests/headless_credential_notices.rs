//! A `-p` run prints the credential notices of its session on stderr as it ends; stdout stays the
//! run's own output. The test env pins the file store; the real keychain is never reached.

use xai_grok_test_support::{
    MockInferenceServer, TestSandbox, agent_tokio_command_at, run_headless_in_sandbox_borrowed,
};

/// A server whose env refers to a stored value the store does not hold.
const CONFIG: &str = "[mcp_servers.svc]\ncommand = \"true\"\n\
                      env = { TOKEN = \"secret:mcp.svc.env.TOKEN.0123abcd\" }\n";

const NOT_STARTED: &str = "MCP servers svc did not start: a secret value they refer to is not in \
                           the credential store. Set it again with `mlx agent mcp add`.";

#[tokio::test]
async fn a_p_run_prints_its_credential_notices_on_stderr_once() {
    let server = MockInferenceServer::start()
        .await
        .expect("start mock server");
    let sandbox = TestSandbox::builder().mock_url(server.url()).build();
    std::fs::write(sandbox.grok_home().join("config.toml"), CONFIG).expect("config");
    let mut cmd = agent_tokio_command_at(env!("CARGO_BIN_EXE_mlx-agent"));
    cmd.args(["-p", "say hello"])
        .current_dir(sandbox.workspace());

    let result = run_headless_in_sandbox_borrowed(cmd, &sandbox).await;

    assert!(
        result.status.success() && !result.timed_out,
        "{:?}\nstdout:\n{}\nstderr:\n{}",
        result.status,
        result.stdout,
        result.stderr
    );
    assert_eq!(
        1,
        result.stderr.matches(NOT_STARTED).count(),
        "{}",
        result.stderr
    );
    assert!(
        !result.stdout.contains("did not start"),
        "{}",
        result.stdout
    );
}
