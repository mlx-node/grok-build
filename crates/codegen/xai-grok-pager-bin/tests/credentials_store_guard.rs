//! A test build of the agent keeps credentials in the file store even when nothing pins it.
//!
//! Every other test starts the agent through `xai_grok_test_support::agent_command*`, which sets
//! `MLX_AGENT_CREDENTIALS_STORE=file`. This one starts it with that variable removed, so a test that
//! forgets the builder still cannot reach the OS keychain.

use std::process::{Command, Stdio};

fn expected_reason() -> &'static str {
    if cfg!(not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "linux"
    ))) {
        "platform"
    } else if cfg!(feature = "os-keychain") {
        "temp-home"
    } else {
        "not-built"
    }
}

#[test]
fn agent_with_no_store_env_uses_the_file_store() {
    let home = tempfile::tempdir().expect("temp home");
    let grok_home = home.path().join(".mlx-agent");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mlx-agent"));
    cmd.arg("credentials-store")
        .env_remove(xai_grok_secrets::STORE_ENV)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("GROK_HOME", &grok_home)
        .stdin(Stdio::null());
    xai_tty_utils::detach_std_command(&mut cmd);
    let output = cmd.output().expect("run mlx-agent credentials-store");

    assert!(
        output.status.success(),
        "credentials-store failed (exit {:?}): {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        format!("storage=file reason={}", expected_reason())
    );
    assert!(
        !grok_home.join(xai_grok_secrets::ENCRYPTED_FILE).exists(),
        "reporting the store must not create the keychain store"
    );
}
