#![allow(
    unused_imports,
    unused_variables,
    unused_mut,
    unreachable_code,
    dead_code
)]
//! High-performance git worktree creation using CoW cloning.
//!
//! This crate provides fast worktree creation by:
//! 1. Using `git worktree add --no-checkout` (instant metadata creation)
//! 2. Parallel CoW file cloning with hash-based sharding
//! 3. Optional dirty file replication and ignored file copying
//! 4. BTRFS snapshot support on Linux for O(1) cloning
//! 5. SQLite metadata tracking (behind `metadata` feature)
#![deny(clippy::indexing_slicing)]
mod api;
#[cfg(feature = "metadata")]
mod auto_gc;
#[cfg(target_os = "linux")]
pub mod btrfs;
mod copy;
#[cfg(feature = "metadata")]
pub mod db;
#[cfg(feature = "metadata")]
pub mod discovery;
mod git;
mod metrics;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod mount_info;
#[cfg(test)]
mod test_support;
pub(crate) mod time;
#[cfg(target_os = "linux")]
pub(crate) mod util;
mod worktree;
#[cfg(target_os = "linux")]
pub use api::cleanup_orphaned_btrfs_snapshots;
#[cfg(feature = "metadata")]
pub use api::gc::{GcOptions, GcReport, KeptWorktree, gc_worktrees, gc_worktrees_with_delegate};
#[cfg(feature = "metadata")]
pub use api::remove_worktree_in;
pub use api::{
    ActiveMountError, BtrfsDelegate, CleanupReport, CopyReport, CreationMode,
    DelegateSnapshotResult, DirtyFilesReport, ENOSPC_OS_MESSAGE, IgnoredFilesMode,
    OUT_OF_DISK_CONTEXT, RemoveReport, WorkingTreeMode, WorktreeBuilder, WorktreeReport,
    cleanup_worktrees_in, cleanup_worktrees_in_with_delegate, ensure_no_active_mount,
    remove_worktree, remove_worktree_with_delegate,
};
#[cfg(feature = "metadata")]
pub use auto_gc::{
    AutoGcOutcome, AutoGcReport, ENV_AUTO_GC, ENV_AUTO_GC_DRY_RUN, ENV_AUTO_GC_MAX_AGE,
    ENV_AUTO_GC_REBUILD, ResolvedWorktreeAutoGc, WorktreeAutoGcLayer, clear_auto_gc_env_for_test,
    maybe_auto_gc, resolve_worktree_auto_gc_from_layers, run_auto_gc_pass,
};
#[cfg(feature = "metadata")]
pub use db::{
    DbStats, ListFilter, META_KEY_LABEL, RegistryOpen, SqliteFailureKind, WorktreeDb, WorktreeKind,
    WorktreeRecord, WorktreeStatus, classify_sqlite_error, now_epoch_secs, resolve_grok_home,
};
#[cfg(feature = "metadata")]
pub use discovery::{
    RebuildReport, WORKTREE_DEPTH, WORKTREE_POOL_DIR, WORKTREES_DIR, discover_worktrees,
    managed_worktree_roots, path_under_managed_worktree_roots, path_under_worktree_roots,
    rebuild_worktree_db,
};
pub use git::checkout::{
    rehydrate_worktree_from_ref, snapshot_worktree_to_ref, transfer_snapshot_to_repo,
};
pub use git::{
    KeepReason, Reclaim, reclaimable_after_snapshot, remove_stale_worktree_registration,
    remove_stale_worktree_registrations_under,
};
pub use metrics::{
    DisposeMethod, grove_wt_create_count, grove_wt_create_last_duration_ns, record_grove_wt_create,
    record_grove_wt_dispose,
};
#[cfg(target_os = "linux")]
pub use worktree::execute::cleanup_snapshot_git_state;
pub use worktree::{ArmSkip, WorktreeArm, render_arm_skips};
