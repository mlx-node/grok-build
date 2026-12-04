//! Storage backends. A backend only reads and replaces the whole document; locking, change
//! detection and selection live in [`crate::CredentialStore`].

mod file;
mod keychain;
mod memory;

pub(crate) use file::FileBackend;
pub(crate) use keychain::KeychainBackend;
pub(crate) use memory::MemoryBackend;

use std::path::PathBuf;

use crate::error::Result;
use crate::lock::StoreLock;
use crate::model::Credentials;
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
