//! `mlx-agent mcp add` keeps `-e` values out of config.toml and never prints them.

use std::path::Path;
use std::process::{Output, Stdio};

const SENTINEL: &str = "sk-cli-sentinel-5c2e";

fn mcp_add(home: &Path, args: &[&str], stdin: Option<&str>) -> Output {
    let mut cmd = xai_grok_test_support::agent_command_at(env!("CARGO_BIN_EXE_mlx-agent"));
    cmd.args(["mcp", "add"])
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
    cmd.output().expect("run mlx-agent mcp add")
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
