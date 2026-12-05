//! `mlx-agent mcp add` keeps `-e` values out of config.toml and never prints them; `mcp list`
//! describes values and prints only literals, and only when asked.

use std::path::Path;
use std::process::{Output, Stdio};

const SENTINEL: &str = "sk-cli-sentinel-5c2e";

fn mcp_add(home: &Path, args: &[&str], stdin: Option<&str>) -> Output {
    mcp(home, "add", args, stdin)
}

fn mcp(home: &Path, command: &str, args: &[&str], stdin: Option<&str>) -> Output {
    mcp_with_env(home, command, args, stdin, &[])
}

fn mcp_with_env(
    home: &Path,
    command: &str,
    args: &[&str],
    stdin: Option<&str>,
    env: &[(&str, &str)],
) -> Output {
    let mut cmd = xai_grok_test_support::agent_command_at(env!("CARGO_BIN_EXE_mlx-agent"));
    cmd.args(["mcp", command])
        .args(args)
        .envs(env.iter().copied())
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("GROK_HOME", home.join(".mlx-agent"))
        .current_dir(home)
        .stdin(match stdin {
            Some(text) => {
                let input = home.join("stdin.txt");
                std::fs::write(&input, text).expect("write stdin file");
                Stdio::from(std::fs::File::open(&input).expect("open stdin file"))
            }
            None => Stdio::null(),
        });
    xai_tty_utils::detach_std_command(&mut cmd);
    cmd.output().expect("run mlx-agent mcp")
}

fn all_output(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn a_value_from_stdin_lands_in_the_store_and_config_holds_a_ref() {
    let home = tempfile::tempdir().expect("home");
    let output = mcp_add(
        home.path(),
        &[
            "gh",
            "-e",
            "TOKEN",
            "--secret-stdin",
            "--",
            "npx",
            "-y",
            "srv",
        ],
        Some(&format!("{SENTINEL}\n")),
    );
    let printed = all_output(&output);
    assert!(output.status.success(), "{printed}");
    assert!(
        printed.contains("Stored in the credential store: TOKEN"),
        "{printed}"
    );
    assert!(!printed.contains(SENTINEL), "{printed}");

    let agent_home = home.path().join(".mlx-agent");
    let config = std::fs::read_to_string(agent_home.join("config.toml")).expect("config");
    assert!(config.contains("secret:mcp.gh.env.TOKEN."), "{config}");
    assert!(!config.contains(SENTINEL), "{config}");
    let store = std::fs::read_to_string(agent_home.join("credentials.json")).expect("store");
    assert!(store.contains(SENTINEL), "the value is in the file store");
}

#[test]
fn a_value_named_without_one_and_no_terminal_fails_and_writes_nothing() {
    let home = tempfile::tempdir().expect("home");
    let output = mcp_add(home.path(), &["gh", "-e", "TOKEN", "--", "npx"], None);
    let printed = all_output(&output);
    assert!(!output.status.success(), "{printed}");
    assert!(printed.contains("No value for TOKEN"), "{printed}");
    assert!(!home.path().join(".mlx-agent").join("config.toml").exists());
}

#[test]
fn a_value_for_a_relative_command_is_refused_and_nothing_is_written() {
    let home = tempfile::tempdir().expect("home");
    let pair = format!("TOKEN={SENTINEL}");
    let output = mcp_add(home.path(), &["local", "-e", &pair, "--", "./server"], None);
    let printed = all_output(&output);
    assert!(!output.status.success(), "{printed}");
    assert!(printed.contains("--env-plain"), "{printed}");
    assert!(!printed.contains(SENTINEL), "{printed}");
    let agent_home = home.path().join(".mlx-agent");
    assert!(!agent_home.join("config.toml").exists());
    assert!(!agent_home.join("credentials.json").exists());
}

#[test]
fn a_refused_add_does_not_echo_the_value() {
    let home = tempfile::tempdir().expect("home");
    let pair = format!("TOKEN={SENTINEL}");
    let output = mcp_add(
        home.path(),
        &["gh", "-e", &pair, "-e", &pair, "--", "npx"],
        None,
    );
    let printed = all_output(&output);
    assert!(!output.status.success(), "{printed}");
    assert!(
        printed.contains("TOKEN is given more than once"),
        "{printed}"
    );
    assert!(!printed.contains(SENTINEL), "{printed}");
}

/// The config file and the store, as `mcp add` left them under `home` ("" when absent).
fn written(home: &Path) -> (String, String) {
    let agent_home = home.join(".mlx-agent");
    let read = |name: &str| std::fs::read_to_string(agent_home.join(name)).unwrap_or_default();
    (read("config.toml"), read("credentials.json"))
}

#[test]
fn a_bare_variable_header_is_written_as_text() {
    let home = tempfile::tempdir().expect("home");
    let output = mcp_add(
        home.path(),
        &[
            "--transport",
            "http",
            "api",
            "https://mcp.example.com/mcp",
            "-H",
            "Authorization: Bearer $TOKEN",
        ],
        None,
    );
    assert!(output.status.success(), "{}", all_output(&output));
    let (config, store) = written(home.path());
    assert!(
        config.contains("Authorization = \"Bearer $TOKEN\""),
        "{config}"
    );
    assert!(!store.contains("Bearer"), "{store}");
}

/// A `-e` value is read with the one `$VAR` pass the server build runs: an unclosed `${` is text,
/// and `$$` is one `$`.
#[test]
fn an_unclosed_brace_value_is_stored() {
    let home = tempfile::tempdir().expect("home");
    let pair = format!("TOKEN={SENTINEL}${{ss");
    let output = mcp_add(home.path(), &["gh", "-e", &pair, "--", "npx"], None);
    assert!(output.status.success(), "{}", all_output(&output));
    let (config, store) = written(home.path());
    assert!(config.contains("secret:mcp.gh.env.TOKEN."), "{config}");
    assert!(!config.contains(SENTINEL), "{config}");
    assert!(store.contains(&format!("{SENTINEL}${{ss")), "{store}");
}

#[test]
fn a_dollar_escape_is_stored_as_one_dollar() {
    let home = tempfile::tempdir().expect("home");
    let pair = format!("TOKEN=a$${SENTINEL}");
    let output = mcp_add(home.path(), &["gh", "-e", &pair, "--", "npx"], None);
    assert!(output.status.success(), "{}", all_output(&output));
    let (config, store) = written(home.path());
    assert!(config.contains("secret:mcp.gh.env.TOKEN."), "{config}");
    assert!(store.contains(&format!("\"a${SENTINEL}\"")), "{store}");
}

/// With the variable set, the server would get its value in the text, and a stored value would
/// not have it: the add is refused, naming the key and the variable but not the value.
#[test]
fn a_value_naming_a_set_variable_is_refused() {
    const SET: &str = "MLX_AGENT_TEST_ADD_SET_VARIABLE";
    let home = tempfile::tempdir().expect("home");
    let pair = format!("TOKEN={SENTINEL}${SET}");
    let mut cmd = xai_grok_test_support::agent_command_at(env!("CARGO_BIN_EXE_mlx-agent"));
    cmd.args(["mcp", "add", "gh", "-e", &pair, "--", "npx"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("GROK_HOME", home.path().join(".mlx-agent"))
        .env(SET, "1")
        .current_dir(home.path())
        .stdin(Stdio::null());
    xai_tty_utils::detach_std_command(&mut cmd);
    let output = cmd.output().expect("run mlx-agent mcp add");
    let printed = all_output(&output);
    assert!(!output.status.success(), "{printed}");
    assert!(printed.contains("TOKEN"), "{printed}");
    assert!(printed.contains(SET), "{printed}");
    assert!(!printed.contains(SENTINEL), "{printed}");
    let agent_home = home.path().join(".mlx-agent");
    assert!(!agent_home.join("config.toml").exists());
    assert!(!agent_home.join("credentials.json").exists());
}

#[test]
fn mcp_list_json_describes_values_and_prints_only_literals_when_asked() {
    const PLAIN: &str = "plain-sentinel-0e41";
    let home = tempfile::tempdir().expect("home");
    let output = mcp_add(
        home.path(),
        &[
            "gh",
            "-e",
            "TOKEN",
            "--secret-stdin",
            "--env-plain",
            &format!("MODE={PLAIN}"),
            "--env-plain",
            "HOME_DIR=${HOME}",
            "--",
            "npx",
            "srv",
        ],
        Some(&format!("{SENTINEL}\n")),
    );
    assert!(output.status.success(), "{}", all_output(&output));
    let home_dir = home.path().to_string_lossy().into_owned();

    let env_rows = |args: &[&str]| -> (serde_json::Value, String) {
        let output = mcp(home.path(), "list", args, None);
        let printed = all_output(&output);
        assert!(output.status.success(), "{printed}");
        assert!(
            !printed.contains(SENTINEL),
            "a stored secret was printed: {printed}"
        );
        assert!(
            !printed.contains(&home_dir),
            "an expanded variable was printed: {printed}"
        );
        let listed: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("list prints JSON");
        let gh = listed
            .as_array()
            .and_then(|servers| servers.iter().find(|server| server["name"] == "gh"))
            .expect("gh is listed")
            .clone();
        (gh["env"].clone(), printed)
    };

    let (env, printed) = env_rows(&["--json"]);
    assert!(
        !printed.contains(PLAIN),
        "a literal was printed unasked: {printed}"
    );
    assert_eq!(
        serde_json::json!([
            {"name": "HOME_DIR", "kind": "env-ref", "stored": false, "plaintext": false, "envVar": "HOME"},
            {"name": "MODE", "kind": "literal", "stored": false, "plaintext": true},
            {"name": "TOKEN", "kind": "secret-ref", "stored": true, "plaintext": false},
        ]),
        env
    );

    let (env, _) = env_rows(&["--json", "--show-values"]);
    assert_eq!(
        serde_json::json!([
            {"name": "HOME_DIR", "kind": "env-ref", "stored": false, "plaintext": false, "envVar": "HOME"},
            {"name": "MODE", "kind": "literal", "stored": false, "plaintext": true, "value": PLAIN},
            {"name": "TOKEN", "kind": "secret-ref", "stored": true, "plaintext": false},
        ]),
        env
    );
}

#[test]
fn mcp_doctor_reports_the_store_and_warns_about_a_secret_arg_without_printing_it() {
    let home = tempfile::tempdir().expect("home");
    let output = mcp_add(
        home.path(),
        &[
            "leaky",
            "--",
            "mlx-agent-test-missing-command",
            "--api-key",
            SENTINEL,
        ],
        None,
    );
    let printed = all_output(&output);
    assert!(output.status.success(), "{printed}");

    let output = mcp(home.path(), "doctor", &["--json"], None);
    let printed = all_output(&output);
    assert!(
        !printed.contains(SENTINEL),
        "a secret arg was printed: {printed}"
    );
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("doctor prints JSON");
    assert_eq!("file", report["credentials"]["store"], "{report}");
    assert_eq!(false, report["credentials"]["locked"], "{report}");
    let leaky = report["servers"]
        .as_array()
        .and_then(|servers| servers.iter().find(|server| server["name"] == "leaky"))
        .expect("leaky is checked");
    assert_eq!(
        "mlx-agent-test-missing-command --api-key <redacted>",
        leaky["target"]
    );
    assert!(
        leaky["warnings"][0]
            .as_str()
            .is_some_and(|warning| warning.starts_with("argument 2 (the value of --api-key)")),
        "{leaky}"
    );

    let output = mcp(home.path(), "doctor", &[], None);
    let printed = all_output(&output);
    assert!(
        !printed.contains(SENTINEL),
        "a secret arg was printed: {printed}"
    );
    assert!(printed.contains("Credential store"), "{printed}");
    assert!(
        printed.contains("! argument 2 (the value of --api-key)"),
        "{printed}"
    );
}

#[test]
fn a_secret_arg_is_stored_and_list_shows_only_its_ref() {
    let home = tempfile::tempdir().expect("home");
    let dsn = format!("postgres://app:{SENTINEL}@db.internal/app");
    let output = mcp_add(
        home.path(),
        &[
            "pg",
            "--secret-arg",
            "2",
            "--",
            "npx",
            "server-postgres",
            &dsn,
        ],
        None,
    );
    let printed = all_output(&output);
    assert!(output.status.success(), "{printed}");
    assert!(
        printed.contains("Stored in the credential store: argument 2"),
        "{printed}"
    );
    assert!(
        printed.contains("with command: npx server-postgres secret:mcp.pg.arg.2."),
        "{printed}"
    );
    assert!(!printed.contains(SENTINEL), "{printed}");
    let (config, store) = written(home.path());
    assert!(config.contains("\"secret:mcp.pg.arg.2."), "{config}");
    assert!(!config.contains(SENTINEL), "{config}");
    assert!(store.contains(&dsn), "the value is in the file store");

    for args in [&[][..], &["--json"][..], &["--json", "--show-values"][..]] {
        let output = mcp(home.path(), "list", args, None);
        let printed = all_output(&output);
        assert!(output.status.success(), "{printed}");
        assert!(!printed.contains(SENTINEL), "{args:?}: {printed}");
        if args.is_empty() {
            assert!(
                printed.contains("pg: npx server-postgres secret:mcp.pg.arg.2."),
                "{printed}"
            );
            continue;
        }
        let listed: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("list prints JSON");
        let listed_args = &listed[0]["args"];
        assert_eq!("server-postgres", listed_args[0], "{listed}");
        assert!(
            listed_args[1]
                .as_str()
                .is_some_and(|arg| arg.starts_with("secret:mcp.pg.arg.2.")),
            "{listed}"
        );
    }
}

#[test]
fn an_add_notes_an_argument_left_as_text_with_the_flag_that_stores_it() {
    let home = tempfile::tempdir().expect("home");
    let output = mcp_add(home.path(), &["gh", "--", "npx", "--token", SENTINEL], None);
    let printed = all_output(&output);
    assert!(output.status.success(), "{printed}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(
            "note: argument 2 (the value of --token) looks like a secret and is written in \
             config.toml as text: add the server again with --secret-arg 2 to store it"
        ),
        "{printed}"
    );
    assert!(!printed.contains(SENTINEL), "{printed}");
}

#[test]
fn list_prints_args_and_url_as_written() {
    const VAR: &str = "MLX_AGENT_TEST_LIST_TOKEN";
    const EXPANDED: &str = "tok-list-sentinel-8a2f";
    let home = tempfile::tempdir().expect("home");
    let agent_home = home.path().join(".mlx-agent");
    std::fs::create_dir_all(&agent_home).expect("agent home");
    std::fs::write(
        agent_home.join("config.toml"),
        format!(
            "[mcp_servers.db]\ncommand = \"npx\"\nargs = [\"--t\", \"${{{VAR}}}\", \"--token\", \
             \"{SENTINEL}\"]\n\n[mcp_servers.api]\nurl = \"https://h.test/mcp?team=${{{VAR}}}&key={SENTINEL}\"\n"
        ),
    )
    .expect("config");
    let list = |args: &[&str]| {
        let output = mcp_with_env(home.path(), "list", args, None, &[(VAR, EXPANDED)]);
        let printed = all_output(&output);
        assert!(output.status.success(), "{printed}");
        assert!(!printed.contains(EXPANDED), "{args:?}: {printed}");
        printed
    };

    let text = list(&[]);
    assert!(
        text.contains(&format!("db: npx --t ${{{VAR}}} --token <redacted>")),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "api: https://h.test/mcp?team=${{{VAR}}}&key=REDACTED"
        )),
        "{text}"
    );
    assert!(!text.contains(SENTINEL), "{text}");
    let json = list(&["--json"]);
    assert!(!json.contains(SENTINEL), "{json}");
    assert!(json.contains(&format!("${{{VAR}}}")), "{json}");
    let shown = list(&["--json", "--show-values"]);
    assert!(shown.contains(SENTINEL), "{shown}");
}
