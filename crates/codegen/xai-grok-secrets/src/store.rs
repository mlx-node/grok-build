use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use xai_grok_config::CredentialStoreSetting;

use crate::backend::{Backend, FileBackend, KeychainBackend, MemoryBackend};
use crate::error::{Result, SecretsError};
use crate::legacy::{LEGACY_RESET_NOTICE, remove_legacy_oauth_file};
use crate::lock::{RefreshLock, StoreLock};
use crate::model::Credentials;
use crate::select::{Backing, Selection, StoreKind, canonical_home, select};

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;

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
    /// This process deleted the old OAuth file and has not reported it yet.
    legacy_reset: AtomicBool,
    /// [`KEY_RESET_NOTICE`] was handed out.
    key_reset_reported: AtomicBool,
}

impl CredentialStore {
    #[cfg(test)]
    pub(crate) fn with_backend(
        home: &Path,
        selection: Selection,
        backend: Box<dyn Backend>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                home: home.to_path_buf(),
                selection,
                backend,
                legacy_reset: AtomicBool::new(false),
                key_reset_reported: AtomicBool::new(false),
            }),
        }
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
        RefreshLock::acquire(&self.inner.home, oauth_key)
    }

    /// The current document, without the lock. Whole-document atomic replaces keep this consistent.
    pub fn load(&self) -> Result<Credentials> {
        self.inner.backend.read()
    }

    /// Read-modify-write under `credentials.lock`. `f` sees the latest document; it is written
    /// back only when `f` succeeds and changed it. A lock, read or write failure fails the call.
    pub fn update<R, E>(&self, f: impl FnOnce(&mut Credentials) -> Result<R, E>) -> Result<R, E>
    where
        E: From<SecretsError>,
    {
        let lock = StoreLock::acquire(&self.inner.home)?;
        let mut document = self.inner.backend.read_for_update(&lock)?;
        let before = document.clone();
        let output = f(&mut document)?;
        if document != before {
            self.inner.backend.write(&document, &lock)?;
        }
        Ok(output)
    }
}

/// The store of the live agent home (`$GROK_HOME`, else `~/.mlx-agent`), selected from
/// `MLX_AGENT_CREDENTIALS_STORE` and `[credentials] store`.
pub fn open_default() -> Result<CredentialStore> {
    let home = xai_dirs::resolve_grok_home().ok_or(SecretsError::NoHome)?;
    open_with(&home, || {
        Ok(xai_grok_config::load_credential_store_setting()?)
    })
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
    let (backing, selection) = select(&home, setting)?;
    // Before pinning: a failed delete leaves the home unpinned, so the next open tries again.
    let legacy_reset = remove_legacy_oauth_file(&home)?;
    let backend: Box<dyn Backend> = match backing {
        Backing::Keychain(key) => Box::new(KeychainBackend::new(&home, key)),
        Backing::File => Box::new(FileBackend::new(&home)),
        Backing::Memory => Box::new(MemoryBackend::default()),
    };
    let store = CredentialStore {
        inner: Arc::new(Inner {
            home: home.clone(),
            selection,
            backend,
            legacy_reset: AtomicBool::new(legacy_reset),
            key_reset_reported: AtomicBool::new(false),
        }),
    };
    pinned.insert(home, store.clone());
    Ok(store)
}
