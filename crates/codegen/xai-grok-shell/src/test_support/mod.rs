pub(crate) mod lsp_runtime;

pub(crate) const TEST_MODEL: &str = "test-model";

/// Permission bits (`mode & 0o777`) of `path`, for owner-only assertions.
#[cfg(unix)]
pub(crate) fn unix_mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// Set `path`'s permission bits, e.g. to simulate umask-default dirs.
#[cfg(unix)]
pub(crate) fn set_unix_mode(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Keep this crate's unit-test binary from writing synthetic events into the real unified log or
/// session-actor entries into the real active-session registry.
/// Runs pre-main so the redirect beats the lazily-opened writer.
/// Integration binaries under `tests/` isolate via `TestSandbox` homes instead.
#[ctor::ctor(unsafe)]
fn redirect_unified_log_for_tests() {
    xai_grok_telemetry::unified_log::redirect_to_temp_for_tests();
    xai_grok_active_sessions::redirect_to_temp_for_tests();
}

/// Test threads get the session thread's stack: a debug-build turn needs 3-4 MiB, libtest's threads get std's 2 MiB.
/// std reads `RUST_MIN_STACK` once, at the first thread spawned without a size, so this runs pre-main.
#[ctor::ctor(unsafe)]
fn session_sized_test_thread_stacks() {
    if std::env::var_os("RUST_MIN_STACK").is_none() {
        // SAFETY: pre-main, before libtest or any test can start a thread, and the other ctor here starts none.
        unsafe {
            std::env::set_var(
                "RUST_MIN_STACK",
                crate::session::acp_session::SESSION_THREAD_STACK_SIZE.to_string(),
            );
        }
    }
}

/// Prepend the hermetic git binary (via `GIT_BIN_PATH`) to `PATH`.
/// `Command::new("git")` in test helpers then resolves to the Bazel-provided static binary instead of system-installed git.
/// Safe to call multiple times; only the first call mutates `PATH`.
pub(crate) fn ensure_hermetic_git_on_path() {
    use std::path::PathBuf;
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        if let Ok(git_bin) = std::env::var("GIT_BIN_PATH") {
            let p = PathBuf::from(&git_bin);
            let p = if p.is_relative() {
                std::env::current_dir().unwrap().join(&p)
            } else {
                p
            };
            if let Some(dir) = p.parent() {
                let cur = std::env::var("PATH").unwrap_or_default();
                unsafe {
                    std::env::set_var("PATH", format!("{}:{}", dir.display(), cur));
                    // git-minimal spawns subcommands (`git stash` invokes `git update-index`) through its exec path That path is baked to a build-machine prefix Helpers live next to the binary, so point the exec path there
                    // Skip the host-fallback wrapper: host git must keep its own exec path
                    if p.file_name().is_some_and(|name| name == "git") {
                        std::env::set_var("GIT_EXEC_PATH", dir);
                    }
                }
            }
        }
    });
}

/// Run `f` with this thread's events written as text; returns `f`'s value and that text.
pub(crate) fn logs_of<T>(f: impl FnOnce() -> T) -> (T, String) {
    #[derive(Clone, Default)]
    struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Logs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let value = tracing::subscriber::with_default(subscriber, f);
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    (value, text)
}
