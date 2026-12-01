//! Local cleanup helpers for workspace spill directories and stale per-session state directories.

use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use prometheus::{IntCounter, IntCounterVec, register_int_counter, register_int_counter_vec};

/// Successful re-enqueues, labelled by artifact name.
static ORPHAN_RECOVERED: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        "grok_workspace_orphan_recovered_total",
        "Queue-item sidecars re-enqueued from disk on startup",
        &["artifact_name"]
    )
    .unwrap()
});

/// Pairs dropped without re-enqueue, labelled by reason.
static ORPHAN_LOST: LazyLock<IntCounterVec> = LazyLock::new(|| {
    register_int_counter_vec!(
        "grok_workspace_orphan_lost_total",
        "Queue-item sidecars dropped on startup (corrupt / orphaned temp file)",
        &["reason"]
    )
    .unwrap()
});

/// Pairs dropped because they exceeded the max age before recovery ran.
static ORPHAN_EXPIRED: LazyLock<IntCounter> = LazyLock::new(|| {
    register_int_counter!(
        "grok_workspace_orphan_expired_total",
        "Queue-item sidecars dropped on startup for exceeding the max age"
    )
    .unwrap()
});

/// Zero-init this module's metric families. See [`crate::init_metrics`].
pub(crate) fn init_metrics() {
    for artifact in [
        "tool_state.json",
        "workspace_environment.json",
        "session_artifact.tar.gz",
    ] {
        ORPHAN_RECOVERED.with_label_values(&[artifact]).inc_by(0);
    }
    for reason in [
        "missing_tmp",
        "sha_mismatch",
        "io_error",
        "parse_error",
        "unsafe_artifact_name",
        "unsafe_session_id",
        "unsafe_gcs_path",
        "gcs_path_session_mismatch",
    ] {
        ORPHAN_LOST.with_label_values(&[reason]).inc_by(0);
    }
    ORPHAN_EXPIRED.inc_by(0);
}

/// Remove `path`, treating an already-absent file as success.
/// Returns `false` only on a real (non-`NotFound`) removal error.
fn remove_if_present(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "restart recovery: failed to remove queue file"
            );
            false
        }
    }
}

/// Delete every spilled queue file left behind from a prior run.
/// Returns the number of files removed.
pub fn purge_spilled_items(workspace_home: &Path) -> u32 {
    let queue_dir = workspace_home.join("upload_queue");
    let entries = match std::fs::read_dir(&queue_dir) {
        Ok(e) => e,
        Err(_) => return 0,
    };
    let mut removed = 0u32;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && remove_if_present(&path) {
            removed += 1;
        }
    }
    if removed > 0 {
        tracing::info!(
            removed,
            "restart recovery: purged spilled queue files"
        );
    }
    removed
}

/// Default maximum age for a per-session state directory before the [`cleanup_stale_sessions`] janitor reclaims it.
pub const DEFAULT_SESSION_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Remove `<workspace_home>/sessions/` dirs whose mtime is older than `max_age`, bounding growth of a long-lived workspace.
/// Mtime advances on atomic-rename persistence, a close-enough last-activity signal. Errors are swallowed so the janitor never fails boot; stray files and future mtimes stay.
pub async fn cleanup_stale_sessions(workspace_home: &Path, max_age: Duration) {
    let sessions_dir = workspace_home.join("sessions");
    let Ok(mut entries) = tokio::fs::read_dir(&sessions_dir).await else {
        return; // No sessions dir yet (first boot).
    };

    let mut removed = 0u32;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(ft) = entry.file_type().await else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let path = entry.path();
        if let Ok(metadata) = tokio::fs::metadata(&path).await
            && let Ok(modified) = metadata.modified()
            && let Ok(age) = modified.elapsed()
            && age > max_age
        {
            match tokio::fs::remove_dir_all(&path).await {
                Ok(()) => {
                    removed += 1;
                    tracing::info!(
                        path = %path.display(),
                        age_secs = age.as_secs(),
                        "cleanup_stale_sessions: removed stale session dir"
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "cleanup_stale_sessions: failed to remove stale session dir"
                    );
                }
            }
        }
    }

    if removed > 0 {
        tracing::info!(
            removed,
            "cleanup_stale_sessions: stale session-dir sweep complete"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    /// Opt-out purge removes every spilled queue file.
    #[test]
    fn purge_spilled_items_removes_all_queue_files() {
        let home = tempfile::TempDir::new().unwrap();
        let queue_dir = home.path().join("upload_queue");
        std::fs::create_dir_all(&queue_dir).unwrap();
        let temp = queue_dir.join("abcdef12_turn4_tool_state.json_333_0");
        let sidecar = queue_dir.join("abcdef12_turn4_tool_state.json_333_0.meta.json");
        let lone = queue_dir.join("legacy_lone_temp");
        std::fs::write(&temp, b"zdr-bytes").unwrap();
        std::fs::write(&sidecar, b"{}").unwrap();
        std::fs::write(&lone, b"legacy").unwrap();

        let removed = purge_spilled_items(home.path());

        assert_eq!(removed, 3, "pair + lone file all purged");
        assert!(!temp.exists());
        assert!(!sidecar.exists());
        assert!(!lone.exists());
    }

    #[test]
    fn purge_spilled_items_missing_dir_is_noop() {
        let home = tempfile::TempDir::new().unwrap();
        assert_eq!(purge_spilled_items(home.path()), 0);
    }

    #[tokio::test]
    async fn cleanup_removes_stale_session_dir() {
        let home = tempfile::TempDir::new().unwrap();
        let stale = home.path().join("sessions").join("sess-old");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("tool_state.json"), b"{}").unwrap();
        // Guarantee `age > Duration::ZERO` regardless of mtime resolution.
        tokio::time::sleep(Duration::from_millis(15)).await;

        cleanup_stale_sessions(home.path(), Duration::ZERO).await;

        assert!(
            !stale.exists(),
            "a session dir older than max_age must be removed"
        );
    }

    #[tokio::test]
    async fn cleanup_keeps_fresh_session_dir() {
        let home = tempfile::TempDir::new().unwrap();
        let fresh = home.path().join("sessions").join("sess-new");
        std::fs::create_dir_all(&fresh).unwrap();
        std::fs::write(fresh.join("tool_state.json"), b"{}").unwrap();

        cleanup_stale_sessions(home.path(), Duration::from_secs(3600)).await;

        assert!(
            fresh.exists(),
            "a session dir younger than max_age must be kept"
        );
        assert!(
            fresh.join("tool_state.json").exists(),
            "a kept session dir must retain its contents"
        );
    }

    /// No `sessions/` directory (first boot) is a silent no-op, not a panic.
    #[tokio::test]
    async fn cleanup_missing_sessions_dir_is_noop() {
        let home = tempfile::TempDir::new().unwrap();
        cleanup_stale_sessions(home.path(), Duration::ZERO).await;
        assert!(home.path().exists(), "home is left untouched");
    }

    /// Stray files under `sessions/` are never removed, only directories.
    #[tokio::test]
    async fn cleanup_ignores_non_dir_entries() {
        let home = tempfile::TempDir::new().unwrap();
        let sessions = home.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let stray = sessions.join("stray.txt");
        std::fs::write(&stray, b"not a session dir").unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;

        cleanup_stale_sessions(home.path(), Duration::ZERO).await;

        assert!(
            stray.exists(),
            "stray files under sessions/ must never be removed"
        );
    }

    /// Mixed sweep: the `max_age` comparison is per-entry, not all-or-nothing.
    #[tokio::test]
    async fn cleanup_removes_only_expired_dirs() {
        let home = tempfile::TempDir::new().unwrap();
        let sessions = home.path().join("sessions");
        let old = sessions.join("sess-old");
        let fresh = sessions.join("sess-fresh");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&fresh).unwrap();
        let now = SystemTime::now();
        std::fs::File::open(&old)
            .unwrap()
            .set_modified(now - Duration::from_secs(3600))
            .unwrap();
        std::fs::File::open(&fresh)
            .unwrap()
            .set_modified(now)
            .unwrap();

        cleanup_stale_sessions(home.path(), Duration::from_secs(60)).await;

        assert!(!old.exists(), "the >max_age dir must be removed");
        assert!(
            fresh.exists(),
            "the <max_age dir must survive the same sweep"
        );
    }
}
