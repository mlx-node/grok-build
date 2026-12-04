//! `mlx-agent mcp remove` and the sign-ins a server leaves in the store when a remove's config
//! write landed and its store write did not. Sign-ins are keyed by name and URL for the whole
//! agent home, so only `--leftover-sign-ins` removes them, and only for a name no config of the
//! folder defines. The test env pins the file store; the real keychain is never reached.

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

const SVC_SIGN_IN: &str = "svc:https://svc.example/mcp";
const SVC_QUERY_SIGN_IN: &str =
    "svc:https://other.example/mcp?api_key=sk-leftover-query-secret-0123456789";
const SVCX_SIGN_IN: &str = "svcx:https://svc.example/mcp";
const KEEP_SIGN_IN: &str = "keep:https://keep.example/mcp";
const TOKEN: &str = "at-leftover-sentinel-4f2a";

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

/// A user config that defines `keep` only, and a store that holds sign-ins of `svc` (two URLs),
/// `svcx` and `keep`, each with an access token.
fn leftover_sign_ins(home: &Path) -> PathBuf {
    let dir = agent_home(home);
    std::fs::create_dir_all(&dir).expect("agent home");
    std::fs::write(
        dir.join("config.toml"),
        "[mcp_servers.keep]\nurl = \"https://keep.example/mcp\"\n",
    )
    .expect("config");
    let entry = serde_json::json!({
        "client_id": "c",
        "token_response": {"access_token": TOKEN, "token_type": "bearer"},
    });
    let oauth: serde_json::Map<String, serde_json::Value> =
        [SVC_SIGN_IN, SVC_QUERY_SIGN_IN, SVCX_SIGN_IN, KEEP_SIGN_IN]
            .into_iter()
            .map(|key| (key.to_string(), entry.clone()))
            .collect();
    let store = dir.join("credentials.json");
    std::fs::write(&store, serde_json::json!({ "oauth": oauth }).to_string()).expect("store");
    store
}

fn stored_keys(store: &Path) -> Vec<String> {
    let document: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(store).expect("store")).expect("json");
    let mut keys: Vec<String> = document["oauth"]
        .as_object()
        .expect("oauth")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

#[test]
fn a_remove_of_a_name_no_config_defines_leaves_the_store_alone() {
    let home = tempfile::tempdir().expect("home");
    let store = leftover_sign_ins(home.path());
    let before = std::fs::read(&store).expect("store");

    let output = mlx_agent(home.path(), &["mcp", "remove", "svc"]);
    let said = printed(&output);
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert!(
        said.contains("No MCP server named 'svc' in user or project config"),
        "{said}"
    );
    assert_eq!(std::fs::read(&store).expect("store"), before);
}

#[test]
fn the_leftover_flag_removes_only_the_sign_ins_of_that_name() {
    let home = tempfile::tempdir().expect("home");
    let store = leftover_sign_ins(home.path());

    let output = mlx_agent(
        home.path(),
        &["mcp", "remove", "svc", "--leftover-sign-ins"],
    );
    let said = printed(&output);
    assert!(output.status.success(), "{said}");
    assert!(
        said.contains("Removed 2 leftover sign-ins of 'svc':"),
        "{said}"
    );
    assert!(said.contains("https://svc.example/mcp"), "{said}");
    assert!(
        said.contains("https://other.example/mcp?api_key=REDACTED"),
        "{said}"
    );
    assert!(!said.contains(TOKEN), "{said}");
    assert!(!said.contains("sk-leftover-query-secret"), "{said}");
    assert_eq!(
        stored_keys(&store),
        vec![KEEP_SIGN_IN.to_string(), SVCX_SIGN_IN.to_string()]
    );
    let config =
        std::fs::read_to_string(agent_home(home.path()).join("config.toml")).expect("config");
    assert!(config.contains("[mcp_servers.keep]"), "{config}");

    let output = mlx_agent(
        home.path(),
        &["mcp", "remove", "svc", "--leftover-sign-ins"],
    );
    let said = printed(&output);
    assert!(output.status.success(), "{said}");
    assert!(said.contains("No leftover sign-ins of 'svc'"), "{said}");
}

#[test]
fn the_leftover_flag_refuses_while_a_config_defines_the_name() {
    let home = tempfile::tempdir().expect("home");
    let store = leftover_sign_ins(home.path());
    std::fs::write(
        home.path().join(".mcp.json"),
        r#"{"mcpServers":{"svc":{"type":"http","url":"https://svc.example/mcp"}}}"#,
    )
    .expect(".mcp.json");
    let before = std::fs::read(&store).expect("store");

    for name in ["svc", "keep"] {
        let output = mlx_agent(home.path(), &["mcp", "remove", name, "--leftover-sign-ins"]);
        let said = printed(&output);
        assert_eq!(output.status.code(), Some(1), "{said}");
        assert!(
            said.contains(&format!("'{name}' is still defined")),
            "{said}"
        );
        assert_eq!(std::fs::read(&store).expect("store"), before);
    }
}

#[test]
fn the_leftover_flag_takes_no_scope() {
    let home = tempfile::tempdir().expect("home");
    let store = leftover_sign_ins(home.path());
    let before = std::fs::read(&store).expect("store");

    let output = mlx_agent(
        home.path(),
        &[
            "mcp",
            "remove",
            "svc",
            "--leftover-sign-ins",
            "--scope",
            "user",
        ],
    );
    assert!(!output.status.success(), "{}", printed(&output));
    assert_eq!(std::fs::read(&store).expect("store"), before);
}
