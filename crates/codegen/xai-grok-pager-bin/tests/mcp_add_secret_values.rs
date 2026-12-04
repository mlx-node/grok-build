//! `mlx-agent mcp add` keeps `-e` values out of config.toml and never prints them; `mcp list`
//! describes values and prints only literals, and only when asked.

use std::path::Path;
use std::process::{Output, Stdio};

const SENTINEL: &str = "sk-cli-sentinel-5c2e";

fn mcp_add(home: &Path, args: &[&str], stdin: Option<&str>) -> Output {
    mcp(home, "add", args, stdin)
}

fn mcp(home: &Path, command: &str, args: &[&str], stdin: Option<&str>) -> Output {
    let mut cmd = xai_grok_test_support::agent_command_at(env!("CARGO_BIN_EXE_mlx-agent"));
    cmd.args(["mcp", command])
        .args(args)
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
