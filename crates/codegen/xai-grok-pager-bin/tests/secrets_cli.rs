//! `mlx-agent secrets migrate|rekey|reset` against the file store (the test env pins it; the
//! real keychain is never reached), and the store notices that commands opening the store print.

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

const TOKEN: &str = "ghp_cli_migrate_SENTINEL_9d1e";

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

fn write_config(home: &Path, text: &str) -> PathBuf {
    let dir = agent_home(home);
    std::fs::create_dir_all(&dir).expect("agent home");
    let path = dir.join("config.toml");
    std::fs::write(&path, text).expect("config");
    path
}

#[test]
fn the_old_mcp_secrets_command_is_gone() {
    let home = tempfile::tempdir().expect("home");
    for args in [
        &["mcp", "secrets", "migrate"][..],
        &["mcp", "secrets", "reset", "--yes"],
    ] {
        let output = mlx_agent(home.path(), args);
        assert_eq!(Some(2), output.status.code(), "{}", printed(&output));
    }
}

#[test]
fn migrate_moves_a_written_value_once_and_asks_to_rotate_it() {
    let home = tempfile::tempdir().expect("home");
    let config = write_config(
        home.path(),
        &format!(
            "# keep me\n[mcp_servers.gh]\ncommand = \"npx\"\nargs = [\"-y\", \"srv\"]\nenv = \
             {{ GITHUB_TOKEN = \"{TOKEN}\" }}\n"
        ),
    );

    let output = mlx_agent(home.path(), &["mcp", "list"]);
    let listed = printed(&output);
    assert!(output.status.success(), "{listed}");
    assert!(
        listed.contains("1 secret value is written in config.toml as text"),
        "{listed}"
    );
    assert!(!listed.contains(TOKEN), "{listed}");

    let output = mlx_agent(home.path(), &["secrets", "migrate"]);
    let first = printed(&output);
    assert!(output.status.success(), "{first}");
    assert!(
        first.contains("moved 1 value into the credential store: gh.GITHUB_TOKEN"),
        "{first}"
    );
    assert!(first.contains("rotate them"), "{first}");
    assert!(!first.contains(TOKEN), "{first}");

    let text = std::fs::read_to_string(&config).expect("config");
    assert!(text.contains("# keep me"), "{text}");
    assert!(text.contains("secret:mcp.gh.env.GITHUB_TOKEN."), "{text}");
    assert!(!text.contains(TOKEN), "{text}");
    let store =
        std::fs::read_to_string(agent_home(home.path()).join("credentials.json")).expect("store");
    assert!(store.contains(TOKEN), "the value is in the file store");

    let output = mlx_agent(home.path(), &["secrets", "migrate"]);
    let second = printed(&output);
    assert!(output.status.success(), "{second}");
    assert!(
        second.contains("No secret value is written as text"),
        "{second}"
    );
    assert!(!second.contains("rotate"), "{second}");
    assert_eq!(text, std::fs::read_to_string(&config).expect("config"));

    let output = mlx_agent(home.path(), &["mcp", "list"]);
    assert!(
        !printed(&output).contains("as text"),
        "{}",
        printed(&output)
    );
}

#[test]
fn migrate_lists_values_in_other_tools_files_and_leaves_those_files_alone() {
    let home = tempfile::tempdir().expect("home");
    write_config(home.path(), "[plugins]\nenabled = [\"vendor\"]\n");
    let mcp_json = home.path().join(".mcp.json");
    let original = format!(
        "{{\"mcpServers\":{{\"other\":{{\"command\":\"npx\",\"env\":{{\"API_KEY\":\"{TOKEN}\"}}}}}}}}"
    );
    std::fs::write(&mcp_json, &original).expect(".mcp.json");
    let plugin = agent_home(home.path()).join("plugins").join("vendor");
    std::fs::create_dir_all(&plugin).expect("plugin dir");
    std::fs::write(plugin.join("plugin.json"), r#"{"name": "vendor"}"#).expect("plugin.json");
    let plugin_json = plugin.join(".mcp.json");
    let plugin_original = format!(
        "{{\"mcpServers\":{{\"plugged\":{{\"command\":\"npx\",\"args\":[\"--token\",\"{TOKEN}\"]}}}}}}"
    );
    std::fs::write(&plugin_json, &plugin_original).expect("plugin .mcp.json");

    let output = mlx_agent(home.path(), &["secrets", "migrate"]);
    let summary = printed(&output);
    assert!(output.status.success(), "{summary}");
    assert!(
        summary.contains("other (.mcp.json): 1 value is written as text there"),
        "{summary}"
    );
    assert!(
        summary.contains(
            "plugged (a plugin): 1 value is written as text there; that file is not changed: \
             argument 2 (the value of --token)"
        ),
        "{summary}"
    );
    assert!(!summary.contains(TOKEN), "{summary}");
    assert_eq!(original, std::fs::read_to_string(&mcp_json).expect("json"));
    assert_eq!(
        plugin_original,
        std::fs::read_to_string(&plugin_json).expect("plugin json")
    );
}

/// An encrypted store as a keychain build leaves it, plus one copy set aside.
fn leave_an_encrypted_store(home: &Path) -> (PathBuf, PathBuf) {
    let dir = agent_home(home);
    std::fs::create_dir_all(&dir).expect("agent home");
    let enc = dir.join("credentials.enc");
    let orphan = dir.join("credentials.enc.orphan-1700000000");
    std::fs::write(&enc, "{\"v\":1}").expect("enc");
    std::fs::write(&orphan, "{\"v\":1}").expect("orphan");
    (enc, orphan)
}

#[test]
fn reset_without_a_terminal_or_yes_deletes_nothing() {
    let home = tempfile::tempdir().expect("home");
    let (enc, orphan) = leave_an_encrypted_store(home.path());

    let output = mlx_agent(home.path(), &["secrets", "reset"]);
    let said = printed(&output);
    assert!(!output.status.success(), "{said}");
    assert!(said.contains("pass --yes to confirm"), "{said}");
    assert!(enc.exists() && orphan.exists());
}

#[test]
fn an_explicit_file_store_beside_an_encrypted_store_names_reset_and_works_after_it() {
    let home = tempfile::tempdir().expect("home");
    let (enc, orphan) = leave_an_encrypted_store(home.path());
    let add = [
        "mcp",
        "add",
        "gh",
        "--secret-stdin",
        "-e",
        "TOKEN",
        "--",
        "npx",
    ];
    let add_with_stdin = |home: &Path| {
        let input = home.join("stdin.txt");
        std::fs::write(&input, TOKEN).expect("stdin file");
        let mut cmd = xai_grok_test_support::agent_command_at(env!("CARGO_BIN_EXE_mlx-agent"));
        cmd.args(add)
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("GROK_HOME", agent_home(home))
            .current_dir(home)
            .stdin(Stdio::from(std::fs::File::open(&input).expect("stdin")));
        xai_tty_utils::detach_std_command(&mut cmd);
        cmd.output().expect("run mlx-agent mcp add")
    };

    let output = add_with_stdin(home.path());
    let refused = printed(&output);
    assert!(!output.status.success(), "{refused}");
    assert!(refused.contains("mlx agent secrets reset"), "{refused}");
    assert!(!refused.contains("restart the agent"), "{refused}");
    assert!(!refused.contains(TOKEN), "{refused}");

    let output = mlx_agent(home.path(), &["secrets", "rekey"]);
    let rekey = printed(&output);
    assert!(!output.status.success(), "{rekey}");
    assert!(rekey.contains("mlx agent secrets reset"), "{rekey}");

    let output = mlx_agent(home.path(), &["secrets", "reset", "--yes"]);
    let reset = printed(&output);
    assert!(output.status.success(), "{reset}");
    assert!(reset.contains("credentials.enc\n"), "{reset}");
    assert!(
        reset.contains("credentials.enc.orphan-1700000000"),
        "{reset}"
    );
    assert!(!enc.exists() && !orphan.exists());

    let output = add_with_stdin(home.path());
    assert!(output.status.success(), "{}", printed(&output));
    let store =
        std::fs::read_to_string(agent_home(home.path()).join("credentials.json")).expect("store");
    assert!(store.contains(TOKEN));

    let output = mlx_agent(home.path(), &["secrets", "reset", "--yes"]);
    let again = printed(&output);
    assert!(output.status.success(), "{again}");
    assert!(
        again.contains("has no encrypted credential store"),
        "{again}"
    );
    assert!(again.contains("Kept "), "{again}");
    assert!(!again.contains("Sign in to MCP servers again"), "{again}");
    assert!(
        agent_home(home.path()).join("credentials.json").exists(),
        "reset leaves the file store alone"
    );
}

/// `mcp add gh -e TOKEN --secret-stdin -- npx`, with the value on stdin.
fn add_a_stored_value(home: &Path) -> Output {
    let input = home.join("stdin.txt");
    std::fs::write(&input, TOKEN).expect("stdin file");
    let mut cmd = xai_grok_test_support::agent_command_at(env!("CARGO_BIN_EXE_mlx-agent"));
    cmd.args([
        "mcp",
        "add",
        "gh",
        "--secret-stdin",
        "-e",
        "TOKEN",
        "--",
        "npx",
    ])
    .env("HOME", home)
    .env("USERPROFILE", home)
    .env("GROK_HOME", agent_home(home))
    .current_dir(home)
    .stdin(Stdio::from(std::fs::File::open(&input).expect("stdin")));
    xai_tty_utils::detach_std_command(&mut cmd);
    cmd.output().expect("run mlx-agent mcp add")
}

#[test]
fn reset_on_a_file_store_keeps_credentials_json_and_asks_for_no_new_sign_in() {
    let home = tempfile::tempdir().expect("home");
    let output = add_a_stored_value(home.path());
    assert!(output.status.success(), "{}", printed(&output));
    let plaintext = agent_home(home.path()).join("credentials.json");
    let before = std::fs::read(&plaintext).expect("store");
    assert!(String::from_utf8_lossy(&before).contains(TOKEN));

    let output = mlx_agent(home.path(), &["secrets", "reset", "--yes"]);
    let reset = printed(&output);
    assert!(output.status.success(), "{reset}");
    assert!(
        reset.contains("has no encrypted credential store"),
        "{reset}"
    );
    // The store names the canonical home (`/private/var` on macOS, `\\?\` dropped on Windows).
    assert!(
        reset.contains("credentials.json, the file store this process uses"),
        "{reset}"
    );
    assert!(!reset.contains("Deleted"), "{reset}");
    assert!(!reset.contains("Sign in to MCP servers again"), "{reset}");
    assert!(!reset.contains("locked"), "{reset}");
    assert!(!reset.contains(TOKEN), "{reset}");
    assert_eq!(before, std::fs::read(&plaintext).expect("store"));
}

#[test]
fn reset_with_nothing_to_delete_says_so() {
    let home = tempfile::tempdir().expect("home");
    std::fs::create_dir_all(agent_home(home.path())).expect("agent home");

    let output = mlx_agent(home.path(), &["secrets", "reset", "--yes"]);
    let reset = printed(&output);
    assert!(output.status.success(), "{reset}");
    assert!(
        reset.contains("has no encrypted credential store"),
        "{reset}"
    );
    for absent in ["Deleted", "Kept", "Sign in to MCP servers again", "locked"] {
        assert!(!reset.contains(absent), "{absent}: {reset}");
    }
}

#[test]
fn rekey_without_an_encrypted_store_has_nothing_to_do() {
    let home = tempfile::tempdir().expect("home");
    std::fs::create_dir_all(agent_home(home.path())).expect("agent home");
    let output = mlx_agent(home.path(), &["secrets", "rekey"]);
    let said = printed(&output);
    assert!(output.status.success(), "{said}");
    assert!(said.contains("nothing to rekey"), "{said}");
}

const LEGACY_RESET: &str = "MCP sign-ins were reset by the credential store change; sign in again.";

/// The old OAuth file of `home`, left as a link to (or another name of) `target`.
#[cfg(unix)]
fn legacy_oauth_file_elsewhere(home: &Path, target: &Path) -> PathBuf {
    std::fs::write(target, "{\"s:https://x/\": \"legacy-token-SENTINEL\"}").expect("old file");
    std::fs::create_dir_all(agent_home(home)).expect("agent home");
    agent_home(home).join("mcp_credentials.json")
}

/// Deleting a linked old OAuth file removes only the link: a command that opens the store tells
/// the user once, on stderr (stdout is the command's own output), where the plaintext stays.
#[cfg(unix)]
#[test]
fn a_command_that_opens_the_store_names_the_plaintext_copy_a_linked_old_file_leaves() {
    let home = tempfile::tempdir().expect("home");
    let outside = tempfile::tempdir().expect("outside");
    let target = outside.path().join("old-sign-ins.json");
    let legacy = legacy_oauth_file_elsewhere(home.path(), &target);
    std::os::unix::fs::symlink(&target, &legacy).expect("link");

    let output = mlx_agent(home.path(), &["secrets", "rekey"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}{stderr}");
    let copy = format!(
        "A plaintext copy of your MCP sign-ins remains at {}; delete it.",
        dunce::canonicalize(&target).expect("target").display()
    );
    assert_eq!(1, stderr.matches(&copy).count(), "{stderr}");
    assert_eq!(1, stderr.matches(LEGACY_RESET).count(), "{stderr}");
    assert!(!stdout.contains("plaintext copy"), "{stdout}");
    assert!(stdout.contains("nothing to rekey"), "{stdout}");
    assert!(
        target.exists(),
        "the file the link pointed at is never deleted"
    );

    let again = printed(&mlx_agent(home.path(), &["secrets", "rekey"]));
    assert!(!again.contains("plaintext copy"), "told once: {again}");
    assert!(!again.contains(LEGACY_RESET), "told once: {again}");
}

/// `credentials-store` keeps stdout to its one machine-read line; the notices of the store it
/// opened go to stderr.
#[cfg(unix)]
#[test]
fn credentials_store_prints_the_notices_of_the_store_it_opens_on_stderr() {
    let home = tempfile::tempdir().expect("home");
    let other_name = home.path().join("kept-name.json");
    let legacy = legacy_oauth_file_elsewhere(home.path(), &other_name);
    std::fs::hard_link(&other_name, &legacy).expect("hard link");

    let output = mlx_agent(home.path(), &["credentials-store"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}{stderr}");
    assert_eq!("storage=file reason=env", stdout.trim());
    let copy = format!(
        "A plaintext copy of your MCP sign-ins remains under another name (a hard link) of {}; \
         delete it.",
        dunce::canonicalize(agent_home(home.path()))
            .expect("agent home")
            .join("mcp_credentials.json")
            .display()
    );
    assert_eq!(1, stderr.matches(&copy).count(), "{stderr}");
    assert_eq!(1, stderr.matches(LEGACY_RESET).count(), "{stderr}");
    assert!(other_name.exists());
}

/// An argument moves only when named; a name no config file defines stops the run before any
/// file or the store is written.
#[test]
fn migrate_with_an_unknown_selection_exits_1_and_writes_nothing() {
    let home = tempfile::tempdir().expect("home");
    let text = format!("[mcp_servers.gh]\ncommand = \"npx\"\nargs = [\"--token\", \"{TOKEN}\"]\n");
    let config = write_config(home.path(), &text);
    let store = agent_home(home.path()).join("credentials.json");

    let output = mlx_agent(home.path(), &["secrets", "migrate"]);
    let summary = printed(&output);
    assert!(output.status.success(), "{summary}");
    assert!(
        summary.contains(
            "gh argument 2 (the value of --token) looks like a secret: move it with --arg gh:2"
        ),
        "{summary}"
    );
    assert_eq!(text, std::fs::read_to_string(&config).expect("config"));

    let output = mlx_agent(
        home.path(),
        &["secrets", "migrate", "--arg", "gh:2", "--query", "nope:key"],
    );
    let refused = printed(&output);
    assert_eq!(Some(1), output.status.code(), "{refused}");
    assert!(
        refused.contains("nope URL query parameter key"),
        "{refused}"
    );
    assert!(!refused.contains(TOKEN), "{refused}");
    assert_eq!(text, std::fs::read_to_string(&config).expect("config"));
    assert!(!store.exists());

    let output = mlx_agent(home.path(), &["secrets", "migrate", "--arg", "gh:2"]);
    let moved = printed(&output);
    assert!(output.status.success(), "{moved}");
    assert!(
        moved.contains("moved 1 value into the credential store: gh argument 2"),
        "{moved}"
    );
    assert!(!moved.contains(TOKEN), "{moved}");
    let after = std::fs::read_to_string(&config).expect("config");
    assert!(after.contains("secret:mcp.gh.arg.2."), "{after}");
    assert!(!after.contains(TOKEN), "{after}");
    assert!(
        std::fs::read_to_string(&store)
            .expect("store")
            .contains(TOKEN)
    );
}

const API_KEY: &str = "sk-gw-cli-SENTINEL-5e3b";
const GATEWAY: &str = "# gateway\n[model_providers.gw]\nbase_url = \"https://api.example.com/v1\"\n\n[model.gw-model]\nmodel_provider = \"gw\"\n";

fn mlx_agent_with_stdin(home: &Path, args: &[&str], stdin: &str) -> Output {
    let input = home.join("stdin.txt");
    std::fs::write(&input, stdin).expect("stdin file");
    let mut cmd = xai_grok_test_support::agent_command_at(env!("CARGO_BIN_EXE_mlx-agent"));
    cmd.args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("GROK_HOME", agent_home(home))
        .current_dir(home)
        .stdin(Stdio::from(std::fs::File::open(&input).expect("stdin")));
    xai_tty_utils::detach_std_command(&mut cmd);
    cmd.output().expect("run mlx-agent")
}

fn stored_file(home: &Path) -> String {
    std::fs::read_to_string(agent_home(home).join("credentials.json")).expect("store")
}

#[test]
fn set_api_key_from_stdin_stores_the_key_and_prints_only_the_ref() {
    let home = tempfile::tempdir().expect("home");
    let config = write_config(home.path(), GATEWAY);

    let output = mlx_agent_with_stdin(
        home.path(),
        &[
            "secrets",
            "set-api-key",
            "--provider",
            "gw",
            "--secret-stdin",
        ],
        &format!("{API_KEY}\n"),
    );

    let said = printed(&output);
    assert!(output.status.success(), "{said}");
    assert!(
        said.contains(
            "Stored the API key of [model_providers.gw] in the credential store, bound to \
             https://api.example.com:443."
        ),
        "{said}"
    );
    assert!(
        said.contains("secret:model_providers.gw.api_key."),
        "{said}"
    );
    assert!(!said.contains(API_KEY), "{said}");
    let text = std::fs::read_to_string(&config).expect("config");
    assert!(text.contains("# gateway"), "{text}");
    assert!(
        text.contains("api_key = \"secret:model_providers.gw.api_key."),
        "{text}"
    );
    assert!(!text.contains(API_KEY), "{text}");
    assert!(stored_file(home.path()).contains(API_KEY));

    let output = mlx_agent(
        home.path(),
        &["secrets", "remove-api-key", "--provider", "gw"],
    );
    let said = printed(&output);
    assert!(output.status.success(), "{said}");
    assert!(
        said.contains("Its key was deleted from the credential store."),
        "{said}"
    );
    assert!(
        !std::fs::read_to_string(&config)
            .expect("config")
            .contains("api_key")
    );
    assert!(!stored_file(home.path()).contains(API_KEY));
}

#[test]
fn set_api_key_without_a_terminal_or_secret_stdin_changes_nothing() {
    let home = tempfile::tempdir().expect("home");
    let config = write_config(home.path(), GATEWAY);

    let output = mlx_agent(home.path(), &["secrets", "set-api-key", "--provider", "gw"]);

    let said = printed(&output);
    assert_eq!(Some(1), output.status.code(), "{said}");
    assert!(
        said.contains("No value: run in a terminal or pass --secret-stdin"),
        "{said}"
    );
    assert_eq!(GATEWAY, std::fs::read_to_string(&config).expect("config"));
}

#[test]
fn migrate_moves_a_provider_api_key_written_as_text() {
    let home = tempfile::tempdir().expect("home");
    let config = write_config(
        home.path(),
        &format!(
            "{}[mcp_servers.gh]\ncommand = \"npx\"\nenv = {{ TOKEN = \"${{GH_TOKEN}}\" }}\n",
            GATEWAY.replace(
                "base_url = \"https://api.example.com/v1\"\n",
                &format!("base_url = \"https://api.example.com/v1\"\napi_key = \"{API_KEY}\"\n"),
            )
        ),
    );

    // The count `mcp list` prints under its servers is the MCP values plus the API keys.
    let output = mlx_agent(home.path(), &["mcp", "list"]);
    let listed = printed(&output);
    assert!(
        listed.contains("1 secret value is written in config.toml as text"),
        "{listed}"
    );

    // API keys live in the user config only, so a project-scoped run leaves them.
    let output = mlx_agent(home.path(), &["secrets", "migrate", "--scope", "project"]);
    assert!(output.status.success(), "{}", printed(&output));
    assert!(
        std::fs::read_to_string(&config)
            .expect("config")
            .contains(API_KEY)
    );

    let output = mlx_agent(home.path(), &["secrets", "migrate"]);
    let said = printed(&output);
    assert!(output.status.success(), "{said}");
    assert!(
        said.contains(
            "moved the API key of [model_providers.gw] into the credential store, bound to \
             https://api.example.com:443"
        ),
        "{said}"
    );
    assert!(said.contains("rotate them"), "{said}");
    assert!(!said.contains(API_KEY), "{said}");
    let text = std::fs::read_to_string(&config).expect("config");
    assert!(
        text.contains("api_key = \"secret:model_providers.gw.api_key."),
        "{text}"
    );
    assert!(!text.contains(API_KEY), "{text}");
    assert!(stored_file(home.path()).contains(API_KEY));

    let output = mlx_agent(home.path(), &["mcp", "list"]);
    assert!(!printed(&output).contains("written in config.toml as text"));
}

#[test]
fn migrate_lists_the_mcp_values_it_moved_when_the_api_keys_cannot_move() {
    let home = tempfile::tempdir().expect("home");
    let config = write_config(
        home.path(),
        &format!(
            "[mcp_servers.gh]\ncommand = \"npx\"\nenv = {{ GITHUB_TOKEN = \"{TOKEN}\" }}\n\n\
             [model.m]\nmodel = \"m\"\napi_key = \"{API_KEY}\"\nmtls_cert_dir = \"/no-such-dir\"\n"
        ),
    );

    let output = mlx_agent(home.path(), &["secrets", "migrate"]);

    let said = printed(&output);
    assert_eq!(Some(1), output.status.code(), "{said}");
    assert!(
        said.contains("moved 1 value into the credential store: gh.GITHUB_TOKEN"),
        "{said}"
    );
    assert!(said.contains("rotate them"), "{said}");
    assert!(
        said.contains("model.m.mtls_cert_dir requires base_url"),
        "{said}"
    );
    let text = std::fs::read_to_string(&config).expect("config");
    assert!(!text.contains(TOKEN), "{text}");
    assert!(text.contains(API_KEY), "{text}");
}
