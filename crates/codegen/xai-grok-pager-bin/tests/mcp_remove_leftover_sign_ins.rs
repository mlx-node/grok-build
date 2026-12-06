//! `mlx-agent mcp remove` and the sign-ins a server leaves in the store. Sign-ins are keyed by name
//! and URL for the whole agent home, so a remove takes only the one of the removed definition's URL
//! that no other definition the folder reads uses, and `--leftover-sign-ins` removes the rest of a
//! name, only while no config of the folder defines it. The test env pins the file store; the real
//! keychain is never reached.

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

const SVC_SIGN_IN: &str = "svc:https://svc.example/mcp";
const SVC_QUERY_SIGN_IN: &str =
    "svc:https://other.example/mcp?api_key=sk-leftover-query-secret-0123456789";
const SVC_OTHER_SIGN_IN: &str = "svc:https://other.example/mcp";
const SVCX_SIGN_IN: &str = "svcx:https://svc.example/mcp";
const KEEP_SIGN_IN: &str = "keep:https://keep.example/mcp";
const TOKEN: &str = "at-leftover-sentinel-4f2a";

fn mlx_agent(home: &Path, args: &[&str]) -> Output {
    mlx_agent_in(home, home, args)
}

fn mlx_agent_in(home: &Path, cwd: &Path, args: &[&str]) -> Output {
    let mut cmd = xai_grok_test_support::agent_command_at(env!("CARGO_BIN_EXE_mlx-agent"));
    cmd.args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("GROK_HOME", agent_home(home))
        .current_dir(cwd)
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
    signed_in(
        home,
        &[SVC_SIGN_IN, SVC_QUERY_SIGN_IN, SVCX_SIGN_IN, KEEP_SIGN_IN],
    )
}

/// A store that holds a sign-in, with an access token, under each of `keys`.
fn signed_in(home: &Path, keys: &[&str]) -> PathBuf {
    let entry = serde_json::json!({
        "client_id": "c",
        "token_response": {"access_token": TOKEN, "token_type": "bearer"},
    });
    let oauth: serde_json::Map<String, serde_json::Value> = keys
        .iter()
        .map(|key| (key.to_string(), entry.clone()))
        .collect();
    let store = agent_home(home).join("credentials.json");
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

/// A remove takes only the sign-in of the removed definition's own URL, and keeps it while a
/// definition the folder still reads (another scope, `.mcp.json`) has that name and URL.
#[test]
fn a_remove_takes_only_the_sign_in_no_remaining_definition_uses() {
    let home = tempfile::tempdir().expect("home");
    let dir = agent_home(home.path());
    std::fs::create_dir_all(&dir).expect("agent home");
    std::fs::write(
        dir.join("config.toml"),
        "[mcp_servers.svc]\nurl = \"https://svc.example/mcp\"\n",
    )
    .expect("user config");
    let project = home.path().join("project");
    std::fs::create_dir_all(project.join(".mlx-agent")).expect("project");
    std::fs::write(
        project.join(".mlx-agent").join("config.toml"),
        "[mcp_servers.svc]\nurl = \"https://other.example/mcp\"\n",
    )
    .expect("project config");
    std::fs::write(
        project.join(".mcp.json"),
        r#"{"mcpServers":{"svc":{"type":"http","url":"https://svc.example/mcp"}}}"#,
    )
    .expect(".mcp.json");
    let store = signed_in(home.path(), &[SVC_SIGN_IN, SVC_OTHER_SIGN_IN, SVCX_SIGN_IN]);

    let output = mlx_agent_in(
        home.path(),
        &project,
        &["mcp", "remove", "svc", "--scope", "project"],
    );
    assert!(output.status.success(), "{}", printed(&output));
    assert_eq!(
        stored_keys(&store),
        vec![SVC_SIGN_IN.to_string(), SVCX_SIGN_IN.to_string()]
    );

    let output = mlx_agent_in(home.path(), &project, &["mcp", "remove", "svc"]);
    assert!(output.status.success(), "{}", printed(&output));
    let config = std::fs::read_to_string(dir.join("config.toml")).expect("config");
    assert!(!config.contains("[mcp_servers.svc]"), "{config}");
    assert_eq!(
        stored_keys(&store),
        vec![SVC_SIGN_IN.to_string(), SVCX_SIGN_IN.to_string()]
    );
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

/// The config entry is removed and the store write fails: the error names a command, and that
/// exact command (after `mlx agent`) removes the sign-ins once the store can be written again.
#[cfg(unix)]
#[test]
fn the_command_a_kept_sign_in_error_names_removes_the_sign_ins() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().expect("home");
    let dir = agent_home(home.path());
    std::fs::create_dir_all(&dir).expect("agent home");
    // The config is a link to a writable folder, so its write lands while the agent home, where
    // the store is written, stays read-only. The lock files the remove takes are made up front.
    let dotfiles = home.path().join("dotfiles");
    std::fs::create_dir_all(&dotfiles).expect("dotfiles");
    let config = dotfiles.join("config.toml");
    std::fs::write(
        &config,
        "[mcp_servers.keep]\nurl = \"https://keep.example/mcp\"\n\
         [mcp_servers.svc]\nurl = \"https://svc.example/mcp\"\n",
    )
    .expect("config");
    std::os::unix::fs::symlink(&config, dir.join("config.toml")).expect("config link");
    let entry = serde_json::json!({
        "client_id": "c",
        "token_response": {"access_token": TOKEN, "token_type": "bearer"},
    });
    let store = dir.join("credentials.json");
    std::fs::write(
        &store,
        serde_json::json!({ "oauth": { SVC_SIGN_IN: entry, KEEP_SIGN_IN: entry } }).to_string(),
    )
    .expect("store");
    std::fs::write(dir.join(".config-init.lock"), "").expect("config lock");
    std::fs::write(dir.join("credentials.lock"), "").expect("store lock");

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).expect("read-only");
    let output = mlx_agent(home.path(), &["mcp", "remove", "svc"]);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("writable");

    let said = printed(&output);
    assert!(!output.status.success(), "{said}");
    assert!(
        said.contains("MCP server 'svc' was removed, but its sign-in could not be removed"),
        "{said}"
    );
    let body = std::fs::read_to_string(&config).expect("config");
    assert!(!body.contains("[mcp_servers.svc]"), "{body}");
    assert!(
        stored_keys(&store).contains(&SVC_SIGN_IN.to_string()),
        "{said}"
    );

    let named = said
        .rsplit_once("Remove it later with `")
        .and_then(|(_, rest)| rest.split_once('`'))
        .map(|(command, _)| command)
        .unwrap_or_else(|| panic!("no command named: {said}"));
    let args: Vec<&str> = named
        .strip_prefix("mlx agent ")
        .unwrap_or_else(|| panic!("not an `mlx agent` command: {named}"))
        .split_whitespace()
        .collect();
    let output = mlx_agent(home.path(), &args);
    let said = printed(&output);
    assert!(output.status.success(), "{named}: {said}");
    assert!(
        said.contains("Removed 1 leftover sign-in of 'svc':"),
        "{said}"
    );
    assert_eq!(stored_keys(&store), vec![KEEP_SIGN_IN.to_string()]);
}
