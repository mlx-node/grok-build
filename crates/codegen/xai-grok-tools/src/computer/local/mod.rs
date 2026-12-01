pub mod cgroup;
#[cfg(unix)]
pub mod embedded_search_tools;
pub mod file_system;
pub mod mock_fs;
#[cfg(unix)]
pub mod shell_state;
#[cfg(unix)]
pub mod static_shell;
pub mod terminal;
// Unix only, because the tests build their logs with shell tools.
// See `computer::task_log` for the tests that run everywhere.
#[cfg(all(test, unix))]
mod terminal_snapshot_tests;

pub use cgroup::{CgroupMemoryConfig, PROCESS_OOM_EXIT_CODE};
pub use file_system::LocalFs;
pub use mock_fs::MockFs;
pub use terminal::{ExitStatus, LocalTerminalBackend};

/// Per-backend enable state for the bash-harness `find`→`bfs` / `grep`→`ugrep` shadows. Resolved
/// once by the host (config.toml `[toolset.bash]` / env / requirements) and baked into a
/// [`LocalTerminalBackend`] at creation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchShadowConfig {
    pub find_bfs: bool,
    pub grep_ugrep: bool,
}

impl Default for SearchShadowConfig {
    fn default() -> Self {
        Self {
            find_bfs: true,
            grep_ugrep: true,
        }
    }
}

/// Standard child wiring shared by every local shell spawn site: closed stdin, piped stdout,
/// caller-chosen `stderr`, `kill_on_drop`, detach hook, then the child-network filter. Any
/// `fd_mappings` go on before this so they map first in the child.
pub(super) fn wire_child_command(cmd: &mut tokio::process::Command, stderr: std::process::Stdio) {
    // No `process_group(0)`: std runs setpgid() before the pre_exec hooks, so the detach hook's
    // setsid() would fail with EPERM.
    cmd.stdin(xai_tty_utils::null_stdio())
        .stdout(std::process::Stdio::piped())
        .stderr(stderr)
        .kill_on_drop(true);
    xai_tty_utils::detach_command(cmd);
    xai_grok_sandbox::child_net::restrict_child_network(cmd);
}

#[cfg(all(test, target_os = "linux"))]
mod wire_child_command_tests {
    use std::process::Stdio;

    use super::wire_child_command;

    /// `wire_child_command` leaves the child a closed stdin and a session of its own, so it cannot
    /// reach the terminal grok runs in, and the child dies with its handle.
    #[tokio::test]
    async fn wire_child_command_detaches_the_child_and_closes_its_stdin() {
        const PROBE: &str = "read -r line; r=$?; read -r _ _ _ _ _ sid _ < /proc/$$/stat; \
                             echo \"$r $$ $sid\"";
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.args(["-c", PROBE]);
        wire_child_command(&mut cmd, Stdio::null());
        assert!(cmd.get_kill_on_drop());
        let output = cmd.output().await.unwrap();
        assert!(output.status.success(), "{output:?}");
        let out = String::from_utf8_lossy(&output.stdout);
        let fields: Vec<&str> = out.split_whitespace().collect();
        let [read_status, pid, sid] = fields.as_slice() else {
            panic!("probe output {out:?}");
        };
        assert_ne!(
            "0", *read_status,
            "stdin is closed: the read hits end of file"
        );
        assert_eq!(pid, sid, "the child leads a session of its own");
    }
}
