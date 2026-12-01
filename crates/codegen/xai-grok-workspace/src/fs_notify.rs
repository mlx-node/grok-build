//! Bridges [`xai_fsnotify`] into the workspace: the [`WorkspaceEvent::FsChanged`] producer for an
//! exposed root.
//!
//! The producer shares the OS watcher per canonical root ([`xai_fsnotify::shared`]) and never
//! calls `shutdown()` on it; the watcher lives exactly as long as the producer task holds its `Arc`.

use std::path::{Path, PathBuf};

use tokio::sync::broadcast;
use tokio_util::task::AbortOnDropHandle;
use xai_fsnotify::{FsConfig, FsEvent, FsEventKind};
use xai_grok_workspace_types::WorkspaceEvent;

#[cfg(test)]
#[path = "fs_notify_tests.rs"]
mod tests;

/// Most paths one `FsChanged` carries. A watcher batch is unbounded (a tarball extracted into the
/// root); the hub closes a socket on any inbound frame over 8 MiB, and at ~100 bytes a path this
/// keeps a frame two orders of magnitude under that. A `Renamed` batch is at most a `[from, to]`
/// pair and is never split.
const FS_CHANGED_PATHS_PER_FRAME: usize = 1024;

/// Identity mapping onto the wire type; unknown future variants of the `#[non_exhaustive]` source
/// enum fall back to `Modified`.
fn to_workspace_event_kind(kind: FsEventKind) -> xai_grok_workspace_types::FsEventKind {
    match kind {
        FsEventKind::Created => xai_grok_workspace_types::FsEventKind::Created,
        FsEventKind::Modified => xai_grok_workspace_types::FsEventKind::Modified,
        FsEventKind::Removed => xai_grok_workspace_types::FsEventKind::Removed,
        FsEventKind::Renamed => xai_grok_workspace_types::FsEventKind::Renamed,
        _ => xai_grok_workspace_types::FsEventKind::Modified,
    }
}

/// Watch `root` and broadcast each settle window's changed paths as one [`WorkspaceEvent::FsChanged`].
///
/// Watcher init failure (root gone, inotify exhausted) is logged once at warn and the task exits;
/// the workspace keeps serving without change events. The task holds the only strong reference to
/// the shared OS watcher and cannot end on its own, so its handle aborts it on drop: whoever owns
/// the handle owns the watch, and letting go of the handle — `shutdown` or not — releases it.
pub(crate) fn spawn_fs_change_producer(
    root: PathBuf,
    events_tx: broadcast::Sender<WorkspaceEvent>,
) -> AbortOnDropHandle<()> {
    AbortOnDropHandle::new(tokio::spawn(async move {
        // OS-watcher init walks the tree and blocks until every watch is armed. The watcher
        // reports paths under the canonical root (`shared` canonicalizes what it watches), so
        // that, not `root` as given, is what the paths are made relative to.
        let init_root = root.clone();
        let init = tokio::task::spawn_blocking(move || {
            let source = xai_fsnotify::shared(init_root.clone(), FsConfig::default())?;
            Ok::<_, xai_fsnotify::FsNotifyError>((
                source,
                dunce::canonicalize(&init_root).unwrap_or(init_root),
            ))
        })
        .await
        .map_err(|join| join.to_string())
        .and_then(|init| init.map_err(|e| e.to_string()));
        let (source, watch_root) = match init {
            Ok(init) => init,
            Err(error) => {
                tracing::warn!(
                    root = %root.display(),
                    error,
                    "fs change producer: watcher init failed; no FsChanged events for this root"
                );
                return;
            }
        };
        // `source` outlives the loop: dropping the last `Arc` tears down the shared OS watcher.
        forward_fs_changes(source.subscribe(), &events_tx, &watch_root).await;
    }))
}

/// Re-broadcast each `FilesChanged` batch as one `FsChanged` until the source closes. The
/// watcher's settle window is the coalescing unit: a checkout is one frame, not one per file,
/// split only past [`FS_CHANGED_PATHS_PER_FRAME`]. Paths are confined to `root` first
/// ([`confine_to_root`]); a batch with nothing left inside it sends no frame.
async fn forward_fs_changes(
    mut rx: broadcast::Receiver<FsEvent>,
    events_tx: &broadcast::Sender<WorkspaceEvent>,
    root: &Path,
) {
    loop {
        match rx.recv().await {
            Ok(FsEvent::FilesChanged { paths, kind }) => {
                let (mut paths, kind) = confine_to_root(paths, to_workspace_event_kind(kind), root);
                while !paths.is_empty() {
                    let rest = paths.split_off(paths.len().min(FS_CHANGED_PATHS_PER_FRAME));
                    let _ = events_tx.send(WorkspaceEvent::FsChanged { paths, kind });
                    paths = rest;
                }
            }
            Ok(other) => {
                tracing::trace!(?other, "fs change producer: event variant not bridged");
            }
            Err(broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!(
                    lagged = n,
                    "fs change producer lagged; some events were dropped"
                );
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

/// Make `paths` relative to `root` and drop the ones outside it. A rename across the root boundary
/// is reported as the half inside: `Removed` for a file that left the root, `Created` for one that
/// arrived, since a lone-path `Renamed` would not say which. A rename the watcher saw by one path
/// stays a `Renamed` when that path is inside.
fn confine_to_root(
    paths: Vec<PathBuf>,
    kind: xai_grok_workspace_types::FsEventKind,
    root: &Path,
) -> (Vec<PathBuf>, xai_grok_workspace_types::FsEventKind) {
    let relative = |path: &PathBuf| {
        path.strip_prefix(root)
            .ok()
            .filter(|rel| !rel.as_os_str().is_empty())
            .map(Path::to_path_buf)
    };
    let confined = match (kind, paths.as_slice()) {
        (xai_grok_workspace_types::FsEventKind::Renamed, [from, to]) => {
            match (relative(from), relative(to)) {
                (Some(from), Some(to)) => (vec![from, to], kind),
                (Some(from), None) => (vec![from], xai_grok_workspace_types::FsEventKind::Removed),
                (None, Some(to)) => (vec![to], xai_grok_workspace_types::FsEventKind::Created),
                (None, None) => (Vec::new(), kind),
            }
        }
        _ => (paths.iter().filter_map(relative).collect(), kind),
    };
    let dropped = paths.len() - confined.0.len();
    if dropped > 0 {
        tracing::debug!(
            dropped,
            root = %root.display(),
            "fs change producer: dropped paths outside the watch root"
        );
    }
    confined
}
