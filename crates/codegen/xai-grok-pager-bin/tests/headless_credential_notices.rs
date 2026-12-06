//! A `-p` run prints the credential notices of its session on stderr as it ends, also when a signal
//! ends it; stdout stays the run's own output. The test env pins the file store; the real keychain
//! is never reached.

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

/// A `-p` run that SIGINT or SIGTERM ends during its turn still prints on stderr what its
/// credential store did: the next run finds the old sign-in file gone and cannot say it again.
#[cfg(unix)]
#[tokio::test]
async fn a_p_run_ended_by_a_signal_prints_the_credential_store_notices() {
    use tokio::io::AsyncReadExt as _;
    use xai_grok_test_support::{TestOutput, TestProcess, TestProcessConfig};

    for (signal, exit_code) in [(libc::SIGINT, 130), (libc::SIGTERM, 143)] {
        let server = MockInferenceServer::start()
            .await
            .expect("start mock server");
        server.set_foreground_hold();
        let sandbox = TestSandbox::builder().mock_url(server.url()).build();
        std::fs::write(sandbox.grok_home().join("config.toml"), CONFIG).expect("config");
        let legacy = sandbox
            .grok_home()
            .join(xai_grok_secrets::LEGACY_OAUTH_FILE);
        std::fs::write(&legacy, "{}").expect("old sign-in file");
        let mut cmd = agent_tokio_command_at(env!("CARGO_BIN_EXE_mlx-agent"));
        cmd.args(["-p", "say hello"])
            .current_dir(sandbox.workspace());
        let mut run = TestProcess::spawn(
            cmd,
            &sandbox,
            TestProcessConfig::new()
                .label("mlx-agent -p")
                .stdout(TestOutput::Piped)
                .stderr(TestOutput::Piped),
        )
        .expect("spawn mlx-agent -p");
        let mut stderr = run.take_stderr().expect("stderr");
        let stderr = tokio::spawn(async move {
            let mut text = String::new();
            stderr.read_to_string(&mut text).await.map(|_| text)
        });
        let mut stdout = run.take_stdout().expect("stdout");
        let stdout = tokio::spawn(async move {
            let mut text = String::new();
            stdout.read_to_string(&mut text).await.map(|_| text)
        });

        tokio::time::timeout(
            std::time::Duration::from_secs(60),
            server.wait_until_parked_replies(1),
        )
        .await
        .expect("the turn reached the model");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while legacy.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the run never opened its credential store"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let pid = libc::pid_t::try_from(run.pid().expect("pid")).expect("pid fits");
        assert_eq!(0, unsafe { libc::kill(pid, signal) });

        let status = run
            .wait_with_deadline(std::time::Duration::from_secs(60))
            .await
            .expect("wait")
            .expect("the run exits on the signal");
        let stderr = stderr.await.expect("stderr task").expect("stderr");
        let stdout = stdout.await.expect("stdout task").expect("stdout");
        assert_eq!(Some(exit_code), status.code(), "stderr:\n{stderr}");
        assert_eq!(
            1,
            stderr
                .matches(xai_grok_secrets::LEGACY_RESET_NOTICE)
                .count(),
            "signal {signal}, stderr:\n{stderr}"
        );
        assert!(
            !stdout.contains(xai_grok_secrets::LEGACY_RESET_NOTICE),
            "{stdout}"
        );
    }
}
