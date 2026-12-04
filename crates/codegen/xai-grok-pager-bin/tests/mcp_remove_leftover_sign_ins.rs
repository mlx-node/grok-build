//! `mlx-agent mcp remove` of a server whose config entry an earlier remove already deleted while
//! its sign-ins stayed in the store (the config write landed, the store write did not). The test
//! env pins the file store; the real keychain is never reached.

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

const SVC_SIGN_IN: &str = "svc:https://svc.example/mcp";
const KEEP_SIGN_IN: &str = "keep:https://keep.example/mcp";

fn mlx_agent(home: &Path, args: &[&str]) -> Output {
    let mut cmd = xai_grok_test_support::agent_command_at(env!("CARGO_BIN_EXE_mlx-agent"));
    cmd.args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("GROK_HOME", agent_home(home))
        .current_dir(home)
        .stdin(Stdio::null());
    xai_tty_utils::detach_std_command(&mut cmd);
    cmd.output().expect("run mlx-agent")
}

fn agent_home(home: &Path) -> PathBuf {
    home.join(".mlx-agent")
}

fn printed(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A user config without `svc`, and a store that still holds the sign-ins of `svc` and `keep`.
fn leftover_sign_in(home: &Path) -> PathBuf {
    let dir = agent_home(home);
    std::fs::create_dir_all(&dir).expect("agent home");
    std::fs::write(
        dir.join("config.toml"),
        "[mcp_servers.keep]\nurl = \"https://keep.example/mcp\"\n",
    )
    .expect("config");
    let store = dir.join("credentials.json");
    std::fs::write(
        &store,
        format!(
            "{{\"oauth\": {{\"{SVC_SIGN_IN}\": {{\"client_id\": \"s\"}}, \"{KEEP_SIGN_IN}\": \
             {{\"client_id\": \"k\"}}}}}}"
        ),
    )
    .expect("store");
    store
}

#[test]
fn a_retried_remove_drops_the_sign_ins_its_first_attempt_left() {
    let home = tempfile::tempdir().expect("home");
    let store = leftover_sign_in(home.path());

    let output = mlx_agent(home.path(), &["mcp", "remove", "svc"]);
    let said = printed(&output);
    assert!(output.status.success(), "{said}");
    assert!(
        said.contains("Removed leftover sign-ins of 'svc'"),
        "{said}"
    );
    let stored = std::fs::read_to_string(&store).expect("store");
    assert!(!stored.contains(SVC_SIGN_IN), "{stored}");
    assert!(stored.contains(KEEP_SIGN_IN), "{stored}");

    let output = mlx_agent(home.path(), &["mcp", "remove", "svc"]);
    let said = printed(&output);
    assert!(!output.status.success(), "{said}");
    assert!(said.contains("No MCP server named 'svc'"), "{said}");
}

#[test]
fn a_remove_keeps_the_sign_ins_of_a_server_another_config_defines() {
    let home = tempfile::tempdir().expect("home");
    let store = leftover_sign_in(home.path());
    std::fs::write(
        home.path().join(".mcp.json"),
        r#"{"mcpServers":{"svc":{"type":"http","url":"https://svc.example/mcp"}}}"#,
    )
    .expect(".mcp.json");

    let output = mlx_agent(home.path(), &["mcp", "remove", "svc"]);
    let said = printed(&output);
    assert!(!output.status.success(), "{said}");
    assert!(said.contains("No MCP server named 'svc'"), "{said}");
    assert!(
        std::fs::read_to_string(&store)
            .expect("store")
            .contains(SVC_SIGN_IN)
    );
}

#[test]
fn a_scoped_remove_leaves_leftover_sign_ins_alone() {
    let home = tempfile::tempdir().expect("home");
    let store = leftover_sign_in(home.path());

    let output = mlx_agent(home.path(), &["mcp", "remove", "svc", "--scope", "user"]);
    let said = printed(&output);
    assert!(!output.status.success(), "{said}");
    assert!(
        said.contains("No MCP server named 'svc' in user config"),
        "{said}"
    );
    assert!(
        std::fs::read_to_string(&store)
            .expect("store")
            .contains(SVC_SIGN_IN)
    );
}
