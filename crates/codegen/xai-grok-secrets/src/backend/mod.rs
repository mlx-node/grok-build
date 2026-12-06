//! Storage backends. A backend only reads and replaces the whole document; locking, change
//! detection and selection live in [`crate::CredentialStore`].

mod file;
mod keychain;
mod memory;

pub(crate) use file::FileBackend;
pub(crate) use keychain::KeychainBackend;
pub(crate) use memory::MemoryBackend;

use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::lock::StoreLock;
use crate::model::Credentials;
use crate::notice::StoreNotice;
use crate::select::StoreKind;
use crate::store::Rekeyed;

pub(crate) trait Backend: Send + Sync + std::fmt::Debug {
    fn kind(&self) -> StoreKind;

    /// The stored document, empty when nothing was stored yet. A document that exists but cannot
    /// be read is an error, never an empty store: the next write would drop every entry in it.
    fn read(&self) -> Result<Credentials>;

    /// [`Self::read`] for a read-modify-write. With the lock held a backend may repair a state
    /// that [`Self::read`] can only report.
    fn read_for_update(&self, _lock: &StoreLock) -> Result<ForUpdate> {
        self.read().map(ForUpdate::Ready)
    }

    /// Replace the stored document. Only callable with the store lock held.
    fn write(&self, credentials: &Credentials, lock: &StoreLock) -> Result<()>;

    /// The stored file this process moved aside because it can never be read again, if any.
    fn set_aside(&self) -> Option<PathBuf> {
        None
    }

    /// Seal the encrypted store of a home that moved under the key item of the home in use. Only
    /// callable with the store lock held.
    fn rekey(&self, _lock: &StoreLock) -> Result<Rekeyed> {
        Ok(Rekeyed::NoStore)
    }

    /// The encrypted store files were deleted: forget what was read from them.
    fn forget_encrypted(&self) {}

    /// What reads and writes did that the user has not been told yet; each only once.
    fn take_notices(&self) -> Vec<StoreNotice> {
        Vec::new()
    }
}

/// What [`Backend::read_for_update`] found.
#[derive(Debug)]
pub(crate) enum ForUpdate {
    Ready(Credentials),
    /// A file-store process is refreshing an OAuth entry of `credentials.json`, which must not
    /// move into the encrypted store before that refresh saved: the path of the lock it holds
    /// until then. The caller drops the store lock, waits for that one, and reads again.
    FileStoreSavePending(PathBuf),
}

/// Make the rename that just replaced the store file at `path` durable before the update returns:
/// a config published next may refer to what it stored, and the temp file's own sync covers its
/// bytes, not its name. The directory synced is that of the file `path` resolves to (a link under
/// the agent home is written through). A failed sync is logged and the write stands: some
/// filesystems (SMB, exFAT) refuse to sync a directory. Windows has no directory handle to sync;
/// NTFS journals the rename.
pub(crate) fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    {
        let real = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let Some(dir) = real.parent() else {
            return;
        };
        let synced = std::fs::File::open(dir).and_then(|dir| dir.sync_all());
        #[cfg(test)]
        let synced = DIR_SYNC.with_borrow_mut(|hook| match hook {
            Some(hook) => hook(dir, synced),
            None => synced,
        });
        if let Err(e) = synced {
            tracing::warn!(
                dir = %dir.display(),
                error = %e,
                "credentials: the directory of the store could not be synced; the write may not survive a power loss"
            );
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(all(test, unix))]
type DirSyncHook = Box<dyn FnMut(&Path, std::io::Result<()>) -> std::io::Result<()>>;

#[cfg(all(test, unix))]
thread_local! {
    /// Sees each directory sync on this thread and its result, and returns the result to use.
    static DIR_SYNC: std::cell::RefCell<Option<DirSyncHook>> = const { std::cell::RefCell::new(None) };
}

/// Run `f` with `hook` seeing every directory sync on this thread.
#[cfg(all(test, unix))]
pub(crate) fn with_dir_sync_hook<T>(
    hook: impl FnMut(&Path, std::io::Result<()>) -> std::io::Result<()> + 'static,
    f: impl FnOnce() -> T,
) -> T {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            DIR_SYNC.with_borrow_mut(|hook| *hook = None);
        }
    }
    DIR_SYNC.with_borrow_mut(|slot| *slot = Some(Box::new(hook)));
    let _clear = Clear;
    f()
}
