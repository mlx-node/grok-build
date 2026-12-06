//! The one way tests start the agent binary.
//!
//! A spawned agent opens the credential store of its `GROK_HOME`. Every command built here carries
//! [`AGENT_TEST_ENV`], which pins that store to the 0600 file, so no test run can reach the OS
//! keychain whatever the binary was built with. [`AgentEnvClear::agent_env_clear`] replaces a bare
//! `env_clear()`: it clears the inherited environment and puts the pin back.
//!
//! `spawn_policy_tests` fails when test code spawns a program from a computed path or calls
//! `env_clear()` outside the files it lists.

use std::ffi::OsStr;

use crate::env::grok_binary;

#[cfg(test)]
#[path = "spawn_policy_tests.rs"]
mod spawn_policy_tests;

/// The credential store selector the agent reads (`xai_grok_secrets::STORE_ENV`).
pub const CREDENTIALS_STORE_ENV: &str = "MLX_AGENT_CREDENTIALS_STORE";

/// Environment every agent process started by a test gets.
pub const AGENT_TEST_ENV: [(&str, &str); 1] = [(CREDENTIALS_STORE_ENV, "file")];

/// The agent binary ([`grok_binary`]) with [`AGENT_TEST_ENV`].
pub fn agent_command() -> std::process::Command {
    agent_command_at(grok_binary())
}

/// `binary` (an agent build) with [`AGENT_TEST_ENV`].
pub fn agent_command_at(binary: impl AsRef<OsStr>) -> std::process::Command {
    let mut cmd = std::process::Command::new(binary);
    cmd.envs(AGENT_TEST_ENV);
    cmd
}

/// [`agent_command_at`] for Tokio.
pub fn agent_tokio_command_at(binary: impl AsRef<OsStr>) -> tokio::process::Command {
    tokio::process::Command::from(agent_command_at(binary))
}

/// [`agent_command_at`] for a PTY spawn.
pub fn agent_pty_command_at(binary: impl AsRef<OsStr>) -> portable_pty::CommandBuilder {
    let mut cmd = portable_pty::CommandBuilder::new(binary);
    set_agent_test_env(&mut cmd);
    cmd
}

fn set_agent_test_env(cmd: &mut portable_pty::CommandBuilder) {
    for (key, value) in AGENT_TEST_ENV {
        cmd.env(key, value);
    }
}

/// `env_clear()` that keeps [`AGENT_TEST_ENV`].
pub trait AgentEnvClear {
    /// Drop every inherited and earlier-set variable, then set [`AGENT_TEST_ENV`].
    fn agent_env_clear(&mut self) -> &mut Self;
}

impl AgentEnvClear for std::process::Command {
    fn agent_env_clear(&mut self) -> &mut Self {
        self.env_clear().envs(AGENT_TEST_ENV)
    }
}

impl AgentEnvClear for tokio::process::Command {
    fn agent_env_clear(&mut self) -> &mut Self {
        self.env_clear().envs(AGENT_TEST_ENV)
    }
}

impl AgentEnvClear for portable_pty::CommandBuilder {
    fn agent_env_clear(&mut self) -> &mut Self {
        self.env_clear();
        set_agent_test_env(self);
        self
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    fn std_env(cmd: &std::process::Command, key: &str) -> Option<Option<String>> {
        cmd.get_envs()
            .find(|(k, _)| *k == OsStr::new(key))
            .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
    }

    #[test]
    fn selector_matches_the_credential_store() {
        assert_eq!(CREDENTIALS_STORE_ENV, xai_grok_secrets::STORE_ENV);
    }

    #[test]
    fn every_builder_pins_the_file_store() {
        let cmd = agent_command_at("agent");
        assert_eq!(
            std_env(&cmd, CREDENTIALS_STORE_ENV),
            Some(Some("file".into()))
        );

        let cmd = agent_tokio_command_at("agent");
        assert_eq!(
            std_env(cmd.as_std(), CREDENTIALS_STORE_ENV),
            Some(Some("file".into()))
        );

        let cmd = agent_pty_command_at("agent");
        assert_eq!(cmd.get_env(CREDENTIALS_STORE_ENV), Some(OsStr::new("file")));
    }

    #[test]
    fn agent_env_clear_drops_the_rest_and_keeps_the_pin() {
        let mut cmd = std::process::Command::new("agent");
        cmd.env("AMBIENT_MARKER", "1")
            .env(CREDENTIALS_STORE_ENV, "keychain");
        cmd.agent_env_clear();
        assert_eq!(std_env(&cmd, "AMBIENT_MARKER"), None);
        assert_eq!(
            std_env(&cmd, CREDENTIALS_STORE_ENV),
            Some(Some("file".into()))
        );

        let mut cmd = tokio::process::Command::new("agent");
        cmd.env("AMBIENT_MARKER", "1");
        cmd.agent_env_clear();
        assert_eq!(std_env(cmd.as_std(), "AMBIENT_MARKER"), None);
        assert_eq!(
            std_env(cmd.as_std(), CREDENTIALS_STORE_ENV),
            Some(Some("file".into()))
        );

        let mut cmd = portable_pty::CommandBuilder::new("agent");
        cmd.env("AMBIENT_MARKER", "1");
        cmd.agent_env_clear();
        assert_eq!(cmd.get_env("AMBIENT_MARKER"), None);
        assert_eq!(cmd.get_env(CREDENTIALS_STORE_ENV), Some(OsStr::new("file")));
    }
}
