//! A `-p` run prints the credential notices of its session on stderr as it ends, also when a signal
//! ends it or it fails before its turn; stdout stays the run's own output. The test env pins the
//! file store; the real keychain is never reached.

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

/// A `-p` run whose credential store, once opened, deletes an old sign-in file from the agent home
/// and owes the notice that it did.
#[cfg(unix)]
struct StoreMovingRun {
    run: xai_grok_test_support::TestProcess,
    legacy: std::path::PathBuf,
    stdout: tokio::task::JoinHandle<std::io::Result<String>>,
    stderr: tokio::task::JoinHandle<std::io::Result<String>>,
    _sandbox: TestSandbox,
}

#[cfg(unix)]
impl StoreMovingRun {
    fn start(server: &MockInferenceServer, args: &[&str]) -> Self {
        use tokio::io::AsyncReadExt as _;
        use xai_grok_test_support::{TestOutput, TestProcess, TestProcessConfig};

        let sandbox = TestSandbox::builder().mock_url(server.url()).build();
        std::fs::write(sandbox.grok_home().join("config.toml"), CONFIG).expect("config");
        let legacy = sandbox
            .grok_home()
            .join(xai_grok_secrets::LEGACY_OAUTH_FILE);
        std::fs::write(&legacy, "{}").expect("old sign-in file");
        let mut cmd = agent_tokio_command_at(env!("CARGO_BIN_EXE_mlx-agent"));
        cmd.args(args).current_dir(sandbox.workspace());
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
        Self {
            run,
            legacy,
            stdout,
            stderr,
            _sandbox: sandbox,
        }
    }

    /// Sends `signal` once the store has deleted the old file; the exit code, stdout and stderr.
    async fn signal_once_the_store_opened(
        self,
        signal: libc::c_int,
    ) -> (Option<i32>, String, String) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while self.legacy.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the run never opened its credential store"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let pid = libc::pid_t::try_from(self.run.pid().expect("the run is still going"))
            .expect("pid fits");
        assert_eq!(0, unsafe { libc::kill(pid, signal) });
        self.exit().await
    }

    /// Waits for the run to exit; the exit code, stdout and stderr.
    async fn exit(mut self) -> (Option<i32>, String, String) {
        let status = self
            .run
            .wait_with_deadline(std::time::Duration::from_secs(60))
            .await
            .expect("wait")
            .expect("the run exits");
        let stdout = self.stdout.await.expect("stdout task").expect("stdout");
        let stderr = self.stderr.await.expect("stderr task").expect("stderr");
        (status.code(), stdout, stderr)
    }
}

/// The legacy reset notice is on stderr once, and not on stdout.
#[cfg(unix)]
fn assert_the_store_notice_once(stdout: &str, stderr: &str) {
    assert_eq!(
        1,
        stderr
            .matches(xai_grok_secrets::LEGACY_RESET_NOTICE)
            .count(),
        "stderr:\n{stderr}"
    );
    assert!(
        !stdout.contains(xai_grok_secrets::LEGACY_RESET_NOTICE),
        "{stdout}"
    );
}

/// A `-p` run that SIGINT or SIGTERM ends during its turn still prints on stderr what its
/// credential store did: the next run finds the old sign-in file gone and cannot say it again.
#[cfg(unix)]
#[tokio::test]
async fn a_p_run_ended_by_a_signal_prints_the_credential_store_notices() {
    for (signal, exit_code) in [(libc::SIGINT, 130), (libc::SIGTERM, 143)] {
        let server = MockInferenceServer::start()
            .await
            .expect("start mock server");
        server.set_foreground_hold();
        let run = StoreMovingRun::start(&server, &["-p", "say hello"]);

        tokio::time::timeout(
            std::time::Duration::from_secs(60),
            server.wait_until_parked_replies(1),
        )
        .await
        .expect("the turn reached the model");
        let (code, stdout, stderr) = run.signal_once_the_store_opened(signal).await;

        assert_eq!(Some(exit_code), code, "signal {signal}, stderr:\n{stderr}");
        assert_the_store_notice_once(&stdout, &stderr);
    }
}

/// A signal before the turn is not parked: the signal watcher exits at once, and prints what the
/// credential store did first. The run never gets to its turn: `--model` names a model the catalog
/// lacks, and the run fails on it after a catalog fetch the provider holds until it times out.
#[cfg(unix)]
#[tokio::test]
async fn a_p_run_ended_by_a_signal_before_its_turn_prints_the_credential_store_notices() {
    let server = MockInferenceServer::start()
        .await
        .expect("start mock server");
    server.set_hang(true);
    let run = StoreMovingRun::start(&server, &["-p", "say hello", "--model", "no-such-model"]);

    let (code, stdout, stderr) = run.signal_once_the_store_opened(libc::SIGTERM).await;

    assert_eq!(Some(143), code, "stderr:\n{stderr}");
    assert_the_store_notice_once(&stdout, &stderr);
    assert!(!server.has_chat_completion_request());
}

/// A run that fails before its turn never asks the agent for its notices, and still prints what
/// its credential store did. `--model` names a model the catalog lacks; the catalog fetch the
/// provider holds keeps the run going until its bounded wait ends, long after the store opened.
#[cfg(unix)]
#[tokio::test]
async fn a_p_run_that_fails_before_its_turn_prints_the_credential_store_notices() {
    let server = MockInferenceServer::start()
        .await
        .expect("start mock server");
    server.set_hang(true);
    let run = StoreMovingRun::start(&server, &["-p", "say hello", "--model", "no-such-model"]);
    let legacy = run.legacy.clone();

    let (code, stdout, stderr) = run.exit().await;

    assert_eq!(Some(1), code, "stderr:\n{stderr}");
    assert!(
        !legacy.exists(),
        "the run never opened its credential store; stderr:\n{stderr}"
    );
    assert_the_store_notice_once(&stdout, &stderr);
    assert!(!server.has_chat_completion_request());
}
