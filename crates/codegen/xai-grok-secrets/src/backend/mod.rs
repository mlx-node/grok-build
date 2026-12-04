//! Storage backends. A backend only reads and replaces the whole document; locking, change
//! detection and selection live in [`crate::CredentialStore`].

mod file;
mod memory;

pub(crate) use file::FileBackend;
pub(crate) use memory::MemoryBackend;

use crate::error::Result;
use crate::lock::StoreLock;
use crate::model::Credentials;
use crate::select::StoreKind;

pub(crate) trait Backend: Send + Sync + std::fmt::Debug {
    fn kind(&self) -> StoreKind;

    /// The stored document, empty when nothing was stored yet. A document that exists but cannot
    /// be read is an error, never an empty store: the next write would drop every entry in it.
    fn read(&self) -> Result<Credentials>;

    /// Replace the stored document. Only callable with the store lock held.
    fn write(&self, credentials: &Credentials, lock: &StoreLock) -> Result<()>;
}
