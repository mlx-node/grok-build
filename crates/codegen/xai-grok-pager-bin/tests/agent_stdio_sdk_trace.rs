//! `RUST_LOG` naming the ACP SDK at TRACE still keeps the messages a client sends off the agent's
//! stderr: at TRACE the SDK prints each message whole, MCP env and header values included.

use std::process::Stdio;

const CLIENT_NAME: &str = "client-name-sentinel-7d1f";

#[test]
fn sdk_trace_logging_never_prints_a_client_message() {
    let home = tempfile::tempdir().expect("home");
    let input = home.path().join("stdin.jsonl");
    let initialize = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {},
            "clientInfo": { "name": CLIENT_NAME, "version": "1" }
        }
    });
    std::fs::write(&input, format!("{initialize}\n")).expect("write stdin file");
    let mut cmd = xai_grok_test_support::agent_command_at(env!("CARGO_BIN_EXE_mlx-agent"));
    cmd.args(["agent", "stdio"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("GROK_HOME", home.path().join(".mlx-agent"))
        .env("RUST_LOG", "agent_client_protocol=trace")
        .current_dir(home.path())
        .stdin(Stdio::from(
            std::fs::File::open(&input).expect("open stdin file"),
        ));
    xai_tty_utils::detach_std_command(&mut cmd);

    let output = cmd.output().expect("run mlx-agent agent stdio");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("\"id\":1"), "{stdout}");
    assert!(
        stderr.contains("into_typed_dispatch"),
        "the SDK's DEBUG output must still show: {stderr}"
    );
    assert!(!stderr.contains(CLIENT_NAME), "{stderr}");
}
