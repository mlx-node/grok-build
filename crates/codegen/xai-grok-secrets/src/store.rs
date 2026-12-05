use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use xai_grok_config::CredentialStoreSetting;

use crate::backend::{Backend, FileBackend, ForUpdate, KeychainBackend, MemoryBackend};
use crate::error::{Result, SecretsError};
use crate::legacy::{LEGACY_RESET_NOTICE, remove_legacy_oauth_file};
use crate::lock::{FILE_STORE_SAVE_WAIT, RefreshLock, StoreLock, wait_for_file_store_save};
use crate::model::Credentials;
use crate::os::{KeyDelete, key_account};
use crate::select::{
    Backing, OsKey, Selection, SelectionReason, StoreKind, UnavailableReason, canonical_home,
    select,
};
use crate::{ENCRYPTED_FILE, PLAINTEXT_FILE};

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "reset_rekey_tests.rs"]
mod reset_rekey_tests;

/// What the agent tells the user once after this process set aside an encrypted store whose
/// keychain key is gone.
pub const KEY_RESET_NOTICE: &str = "MCP sign-ins and secret values were reset because the system \
     keychain no longer holds the key of the credential store; sign in and set them again.";

/// One store per canonical agent home, decided on first open and kept for the life of the process.
static PINNED: LazyLock<Mutex<HashMap<PathBuf, CredentialStore>>> = LazyLock::new(Default::default);

/// The credential store of one agent home. Cheap to clone; every clone shares the pinned backend.
/// All methods block (file lock, disk, OS key store): call them from `spawn_blocking` in async code.
#[derive(Clone, Debug)]
pub struct CredentialStore {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    home: PathBuf,
    selection: Selection,
    backend: Box<dyn Backend>,
    /// The home's key item, whichever backend is in use, or why this process cannot reach it.
    os_key: OsKey,
    /// This process deleted the old OAuth file and has not reported it yet.
    legacy_reset: AtomicBool,
    /// [`KEY_RESET_NOTICE`] was handed out.
    key_reset_reported: AtomicBool,
    /// How long an update waits in all for file-store refreshes to save.
    file_store_save_wait: Duration,
}

impl CredentialStore {
    #[cfg(test)]
    pub(crate) fn with_backend(
        home: &Path,
        selection: Selection,
        backend: Box<dyn Backend>,
    ) -> Self {
        Self::with_backend_and_key(home, selection, backend, Err(UnavailableReason::NotAllowed))
    }

    #[cfg(test)]
    pub(crate) fn with_backend_and_key(
        home: &Path,
        selection: Selection,
        backend: Box<dyn Backend>,
        os_key: OsKey,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                home: home.to_path_buf(),
                selection,
                backend,
                os_key,
                legacy_reset: AtomicBool::new(false),
                key_reset_reported: AtomicBool::new(false),
                file_store_save_wait: FILE_STORE_SAVE_WAIT,
            }),
        }
    }

    /// Bound the wait of updates for file-store refreshes to save. Before the store is cloned.
    #[cfg(test)]
    pub(crate) fn with_file_store_save_wait(mut self, wait: Duration) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("the store is not shared yet")
            .file_store_save_wait = wait;
        self
    }

    pub fn kind(&self) -> StoreKind {
        self.inner.backend.kind()
    }

    pub fn selection(&self) -> Selection {
        self.inner.selection
    }

    /// The canonical agent home the store belongs to.
    pub fn home(&self) -> &Path {
        &self.inner.home
    }

    /// The encrypted file this process set aside because the keychain no longer holds its key:
    /// the sign-ins and values in it are gone from the store.
    pub fn set_aside(&self) -> Option<PathBuf> {
        self.inner.backend.set_aside()
    }

    /// A reset this process caused and has not reported yet, each once: [`LEGACY_RESET_NOTICE`]
    /// after it deleted the old OAuth file, [`KEY_RESET_NOTICE`] after it set aside an encrypted
    /// store whose key is gone. `None` once both are reported and in every other process.
    pub fn take_reset_notice(&self) -> Option<&'static str> {
        if self.inner.legacy_reset.swap(false, Ordering::SeqCst) {
            return Some(LEGACY_RESET_NOTICE);
        }
        (self.set_aside().is_some() && !self.inner.key_reset_reported.swap(true, Ordering::SeqCst))
            .then_some(KEY_RESET_NOTICE)
    }

    /// Serialize OAuth refreshes of one `"<server>:<url>"` entry across processes. Hold it from
    /// the load through the token request and the save.
    pub fn lock_oauth_refresh(&self, oauth_key: &str) -> Result<RefreshLock> {
        RefreshLock::acquire(&self.inner.home, oauth_key, self.kind() == StoreKind::File)
    }

    /// Hold the refresh lock of one `"<server>:<url>"` entry for its removal, waiting at most
    /// `wait` for a refresh in flight to save. Take it before the update that removes the entry
    /// (the refresh path's order: refresh lock, then `credentials.lock`).
    pub fn lock_oauth_refresh_for_removal(
        &self,
        oauth_key: &str,
        wait: Duration,
    ) -> Result<RefreshLock> {
        RefreshLock::acquire_for_removal(&self.inner.home, oauth_key, wait)
    }

    /// The current document, without the lock. Whole-document atomic replaces keep this consistent.
    pub fn load(&self) -> Result<Credentials> {
        self.inner.backend.read()
    }

    /// Read-modify-write under `credentials.lock`. `f` sees the latest document; it is written
    /// back only when `f` succeeds and changed it. A lock, read or write failure fails the call.
    /// While a file-store process refreshes an entry that `credentials.json` still holds, the
    /// update waits for that refresh to save (up to [`FILE_STORE_SAVE_WAIT`] in all, then a busy
    /// lock error).
    pub fn update<R, E>(&self, f: impl FnOnce(&mut Credentials) -> Result<R, E>) -> Result<R, E>
    where
        E: From<SecretsError>,
    {
        let started = Instant::now();
        let (lock, mut document) = loop {
            let lock = StoreLock::acquire(&self.inner.home)?;
            match self.inner.backend.read_for_update(&lock)? {
                ForUpdate::Ready(document) => break (lock, document),
                // The refresher takes the store lock to save, so it is let go before the wait.
                ForUpdate::FileStoreSavePending(save_lock) => {
                    drop(lock);
                    wait_for_file_store_save(&save_lock, started, self.inner.file_store_save_wait)?;
                }
            }
        };
        let before = document.clone();
        let output = f(&mut document)?;
        if document != before {
            self.inner.backend.write(&document, &lock)?;
        }
        Ok(output)
    }

    /// Seal an encrypted store that names another agent home's key item (`credentials_moved`)
    /// with this home's key, under the store lock. Its sign-ins and values stay as they are.
    pub fn rekey(&self) -> Result<Rekeyed> {
        let lock = StoreLock::acquire(&self.inner.home)?;
        self.inner.backend.rekey(&lock)
    }

    /// Delete the encrypted store of this home, the files set aside beside it, and its key item,
    /// under the store lock. Every sign-in and secret value in them is gone; `credentials.json`
    /// (the file store) is left as it is. The files go first: a key item left behind by a failed
    /// delete seals nothing that still exists.
    pub fn reset(&self) -> Result<ResetReport> {
        let lock = StoreLock::acquire(&self.inner.home)?;
        let mut removed = Vec::new();
        for path in encrypted_files(&self.inner.home)? {
            match std::fs::remove_file(&path) {
                Ok(()) => removed.push(path),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(SecretsError::io(&path, e)),
            }
        }
        self.inner.backend.forget_encrypted();
        let key = match &self.inner.os_key {
            Ok(key) => match key.delete(&lock) {
                Ok(KeyDelete::Deleted) => KeyReset::Deleted,
                Ok(KeyDelete::NotFound) => KeyReset::NotFound,
                Ok(KeyDelete::Locked) => KeyReset::Failed(SecretsError::Locked),
                Ok(KeyDelete::NoSession) => KeyReset::Failed(SecretsError::NoSession),
                Ok(KeyDelete::Denied) => KeyReset::Failed(SecretsError::Denied),
                Ok(KeyDelete::Failed { detail }) => {
                    KeyReset::Failed(SecretsError::KeyStore { detail })
                }
                Err(e) => KeyReset::Failed(e),
            },
            Err(reason) => KeyReset::Unavailable(*reason),
        };
        let plaintext = self.inner.home.join(PLAINTEXT_FILE);
        let kept = (self.kind() == StoreKind::File
            && std::fs::symlink_metadata(&plaintext).is_ok())
        .then_some(plaintext);
        tracing::warn!(
            files = removed.len(),
            "credentials: reset the encrypted store of this agent home"
        );
        Ok(ResetReport {
            removed,
            key,
            key_account: key_account(&self.inner.home),
            kept,
        })
    }
}

/// What [`CredentialStore::rekey`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rekeyed {
    /// There is no encrypted store.
    NoStore,
    /// The encrypted store already uses this home's key item.
    AlreadyCurrent,
    /// The encrypted store is now sealed with this home's key item.
    Rekeyed,
}

/// What [`CredentialStore::reset`] removed.
#[derive(Debug)]
pub struct ResetReport {
    /// `credentials.enc` and the `credentials.enc.orphan-*` files that were deleted.
    pub removed: Vec<PathBuf>,
    pub key: KeyReset,
    /// The account of this home's key item (service [`crate::os::KEY_SERVICE`]).
    pub key_account: String,
    /// `credentials.json` when this process uses the file store and it exists: reset never
    /// deletes it, so its sign-ins and values stay in use.
    pub kept: Option<PathBuf>,
}

/// What happened to the key item.
#[derive(Debug)]
pub enum KeyReset {
    Deleted,
    /// There was none.
    NotFound,
    /// This process cannot reach the OS key store; an item made by another build stays.
    Unavailable(UnavailableReason),
    /// The OS key store refused or failed; the item stays. It seals nothing that still exists.
    Failed(SecretsError),
}

/// `credentials.enc` and every `credentials.enc.orphan-*` beside it, sorted.
fn encrypted_files(home: &Path) -> Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(home) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(SecretsError::io(home, e)),
    };
    let orphan_prefix = format!("{ENCRYPTED_FILE}.orphan-");
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| SecretsError::io(home, e))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name == ENCRYPTED_FILE || name.starts_with(&orphan_prefix) {
            files.push(entry.path());
        }
    }
    files.sort();
    Ok(files)
}

/// The store of the live agent home (`$GROK_HOME`, else `~/.mlx-agent`), selected from
/// `MLX_AGENT_CREDENTIALS_STORE` and `[credentials] store`.
pub fn open_default() -> Result<CredentialStore> {
    let home = xai_dirs::resolve_grok_home().ok_or(SecretsError::NoHome)?;
    open_with(&home, || {
        Ok(xai_grok_config::load_credential_store_setting()?)
    })
}

/// The store of the live agent home if this process already opened it. Never opens one, so a
/// caller that only reports never selects a store or touches the keychain.
pub fn opened_default() -> Option<CredentialStore> {
    let home = canonical_home(&xai_dirs::resolve_grok_home()?).ok()?;
    PINNED.lock().get(&home).cloned()
}

/// The store of `home` with an explicit setting (`MLX_AGENT_CREDENTIALS_STORE` still wins). A home
/// already opened in this process keeps its first selection; `setting` is then ignored.
pub fn open_at(home: &Path, setting: CredentialStoreSetting) -> Result<CredentialStore> {
    open_with(home, || Ok(setting))
}

fn open_with(
    home: &Path,
    setting: impl FnOnce() -> Result<CredentialStoreSetting>,
) -> Result<CredentialStore> {
    let home = canonical_home(home)?;
    // Held across the selection so two threads opening one home cannot pin different backends.
    let mut pinned = PINNED.lock();
    if let Some(store) = pinned.get(&home) {
        return Ok(store.clone());
    }
    let (backing, selection, os_key) = select(&home, setting)?;
    // Before pinning: a failed delete leaves the home unpinned, so the next open tries again.
    let legacy_reset = remove_legacy_oauth_file(&home)?;
    let backend: Box<dyn Backend> = match backing {
        Backing::Keychain(key) => Box::new(KeychainBackend::new(&home, key)),
        Backing::File => Box::new(FileBackend::new(
            &home,
            matches!(
                selection.reason,
                SelectionReason::Env | SelectionReason::Setting
            ),
        )),
        Backing::Memory => Box::new(MemoryBackend::default()),
    };
    let store = CredentialStore {
        inner: Arc::new(Inner {
            home: home.clone(),
            selection,
            backend,
            os_key,
            legacy_reset: AtomicBool::new(legacy_reset),
            key_reset_reported: AtomicBool::new(false),
            file_store_save_wait: FILE_STORE_SAVE_WAIT,
        }),
    };
    pinned.insert(home, store.clone());
    Ok(store)
}
