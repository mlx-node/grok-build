use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;

use super::file::read_plaintext;
use super::{Backend, ForUpdate};
use crate::enc::{self, Envelope};
use crate::error::{Result, SecretsError};
use crate::key::KeyFetcher;
use crate::lock::{RefreshLock, StoreLock, TryRefreshLock};
use crate::model::Credentials;
use crate::os::{DataKey, is_key_account};
use crate::select::StoreKind;
use crate::store::Rekeyed;
use crate::{ENCRYPTED_FILE, PLAINTEXT_FILE};

#[cfg(test)]
#[path = "keychain_tests.rs"]
mod tests;

/// `$GROK_HOME/credentials.enc`, sealed with the data key held in the OS key store.
///
/// ```text
/// read   credentials.json there ─► under the lock its entries are moved in (newer token wins),
///                                  sealed, and only then the plaintext file is deleted; while
///                                  another process refreshes one of them, nothing moves: a read
///                                  sees both merged, an update waits for that refresh to save
///        no file ─► empty
///        account ≠ this home's ─► credentials_moved
///        (gen, mtime, len) as last seen ─► cached document
///        key Found ─► decrypt (tag fails ─► corrupt, left as it is)
///        key NotFound ─► under the lock the file is set aside and the store starts empty;
///                        the store reports the reset once
///        Locked / Denied / TimedOut ─► credentials_locked, never the file store
/// write  file exists ─► its key as the OS holds it now; item gone ─► the held key added back
///                       (another key there ─► credentials_reset, file left); Locked / TimedOut /
///                       failed ─► the held key; Denied ─► error; never a new key
///       no file ─► the key item as the OS holds it now (never a key held from before), or an
///                   add-only new one after an explicit NotFound
/// ```
#[derive(Debug)]
pub(crate) struct KeychainBackend {
    home: PathBuf,
    path: PathBuf,
    /// The file store's document. A home that was on the file store keeps its sign-ins and
    /// values when it moves to the keychain.
    plaintext: PathBuf,
    key: Arc<KeyFetcher>,
    cache: Mutex<Option<Cached>>,
    set_aside: Mutex<Option<PathBuf>>,
}

/// What identifies one write of the file: the envelope's counter plus the file's own stamp, so a
/// replace by another process is seen even if it reused a counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    generation: u64,
    modified: Option<SystemTime>,
    len: u64,
}

#[derive(Debug)]
struct Cached {
    stamp: Stamp,
    document: Credentials,
}

/// What [`KeychainBackend::move_plaintext_in`] did.
enum Moved {
    /// Nothing to move, or moved: sealed and `credentials.json` deleted.
    Done(Credentials),
    /// Not moved, because another process is refreshing an entry of `credentials.json`; both
    /// files are as they were. `merged` is what the store holds once it moves.
    Busy {
        merged: Credentials,
        refresh_lock: PathBuf,
    },
}

impl Moved {
    fn into_document(self) -> Credentials {
        match self {
            Self::Done(document)
            | Self::Busy {
                merged: document, ..
            } => document,
        }
    }
}

/// Where the plaintext of `credentials.json` stays after its name is deleted.
enum PlaintextCopy {
    /// `credentials.json` is a symbolic link to this file.
    LinkTarget(PathBuf),
    /// `credentials.json` is a hard link; this many other names hold the same file.
    #[cfg(unix)]
    OtherNames(u64),
}

enum Loaded {
    Missing,
    Document(Credentials),
    /// The file exists, but the key item that sealed it is gone.
    KeyGone,
}

impl KeychainBackend {
    pub(crate) fn new(home: &Path, key: Arc<KeyFetcher>) -> Self {
        Self {
            home: home.to_path_buf(),
            path: home.join(ENCRYPTED_FILE),
            plaintext: home.join(PLAINTEXT_FILE),
            key,
            cache: Mutex::new(None),
            set_aside: Mutex::new(None),
        }
    }

    /// The file and its envelope, read through one handle so the stamp and the bytes agree.
    fn envelope(&self) -> Result<Option<(Envelope, Stamp)>> {
        let read = self.envelope_of_any_account()?;
        if let Some((envelope, _)) = &read
            && envelope.account != self.key.account()
        {
            return Err(SecretsError::Moved);
        }
        Ok(read)
    }

    /// [`Self::envelope`], also when the file names the key item of another agent home.
    fn envelope_of_any_account(&self) -> Result<Option<(Envelope, Stamp)>> {
        let mut file = match File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(SecretsError::io(&self.path, e)),
        };
        let metadata = file
            .metadata()
            .map_err(|e| SecretsError::io(&self.path, e))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|e| SecretsError::io(&self.path, e))?;
        let envelope = Envelope::parse(&bytes).map_err(|detail| self.corrupt(detail))?;
        let stamp = Stamp {
            generation: envelope.generation,
            modified: metadata.modified().ok(),
            len: metadata.len(),
        };
        Ok(Some((envelope, stamp)))
    }

    fn load(&self) -> Result<Loaded> {
        let Some((envelope, stamp)) = self.envelope()? else {
            return Ok(Loaded::Missing);
        };
        if let Some(cached) = &*self.cache.lock()
            && cached.stamp == stamp
        {
            return Ok(Loaded::Document(cached.document.clone()));
        }
        let Some(key) = self.key.fetch()? else {
            return Ok(Loaded::KeyGone);
        };
        let document = match enc::open(&key, self.key.account(), &envelope) {
            Ok(document) => document,
            // The key held from an earlier read is stale when another process set the file aside
            // and sealed a new one under a new key item.
            Err(detail) => match self.key.fetch_from_os()? {
                Some(current) if current.as_bytes() != key.as_bytes() => {
                    enc::open(&current, self.key.account(), &envelope)
                        .map_err(|detail| self.corrupt(detail))?
                }
                Some(_) => return Err(self.corrupt(detail)),
                None => return Ok(Loaded::KeyGone),
            },
        };
        *self.cache.lock() = Some(Cached {
            stamp,
            document: document.clone(),
        });
        Ok(Loaded::Document(document))
    }

    /// Move the unreadable file to `credentials.enc.orphan-<unix seconds>` so the store can start
    /// again. Renamed, not deleted: a restored key item would make it readable again.
    fn set_file_aside(&self, _lock: &StoreLock) -> Result<PathBuf> {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or_default();
        let base = format!("{ENCRYPTED_FILE}.orphan-{seconds}");
        let mut orphan = self.path.with_file_name(&base);
        let mut n = 1u32;
        while std::fs::symlink_metadata(&orphan).is_ok() {
            orphan = self.path.with_file_name(format!("{base}-{n}"));
            n = n.saturating_add(1);
        }
        std::fs::rename(&self.path, &orphan).map_err(|e| SecretsError::io(&self.path, e))?;
        tracing::warn!(
            orphan = %orphan.display(),
            "credentials: the keychain key of the encrypted store is gone; set the file aside and started empty"
        );
        *self.cache.lock() = None;
        *self.set_aside.lock() = Some(orphan.clone());
        Ok(orphan)
    }

    /// [`Backend::read_for_update`]: the encrypted document (set aside first when its key is
    /// gone), with `credentials.json` moved in.
    fn read_locked(&self, lock: &StoreLock) -> Result<Moved> {
        let document = match self.load()? {
            Loaded::Missing => Credentials::default(),
            Loaded::Document(document) => document,
            Loaded::KeyGone => {
                self.set_file_aside(lock)?;
                Credentials::default()
            }
        };
        self.move_plaintext_in(document, lock)
    }

    /// Move the entries of `credentials.json` into `document` and seal it, then delete the
    /// plaintext file. A crash between the seal and the delete only repeats the move, which then
    /// changes nothing.
    ///
    /// A process pinned to the file store may be refreshing one of those entries: it spent the
    /// refresh token it read and saves the rotated one into `credentials.json`, which it can only
    /// do while no encrypted store exists. So the move runs only while it holds the refresh lock
    /// of every entry there (same order as a refresh: refresh lock, then store lock; tried, never
    /// waited for under the store lock). One this process holds is its own refresh, which saves
    /// into this store.
    fn move_plaintext_in(&self, mut document: Credentials, lock: &StoreLock) -> Result<Moved> {
        let copy = self.plaintext_copy()?;
        let Some(plaintext) = read_plaintext(&self.plaintext)? else {
            return Ok(Moved::Done(document));
        };
        let mut refreshes = Vec::new();
        for oauth_key in plaintext.oauth.keys() {
            match RefreshLock::try_acquire(&self.home, oauth_key)? {
                TryRefreshLock::Locked(refresh) => refreshes.push(refresh),
                TryRefreshLock::HeldHere => {}
                TryRefreshLock::Busy(refresh_lock) => {
                    document.absorb(plaintext);
                    return Ok(Moved::Busy {
                        merged: document,
                        refresh_lock,
                    });
                }
            }
        }
        let before = document.clone();
        document.absorb(plaintext);
        if document != before {
            self.write(&document, lock)?;
        }
        match std::fs::remove_file(&self.plaintext) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(SecretsError::io(&self.plaintext, e)),
        }
        drop(refreshes);
        match copy {
            None => tracing::info!(
                from = %self.plaintext.display(),
                to = %self.path.display(),
                "credentials: moved the file store into the encrypted store"
            ),
            Some(PlaintextCopy::LinkTarget(target)) => tracing::warn!(
                from = %self.plaintext.display(),
                remaining = %target.display(),
                "credentials: moved the file store into the encrypted store and removed the \
                 link; the file it pointed at still holds the sign-ins and values in plaintext: \
                 delete it"
            ),
            #[cfg(unix)]
            Some(PlaintextCopy::OtherNames(other_names)) => tracing::warn!(
                from = %self.plaintext.display(),
                other_names,
                "credentials: moved the file store into the encrypted store; the plaintext file \
                 has other names (hard links) that still hold the sign-ins and values: delete them"
            ),
        }
        Ok(Moved::Done(document))
    }

    /// A copy of `credentials.json` that deleting that name leaves behind. Asked before the move:
    /// once the link is gone, nothing names the file it pointed at. The copy is never deleted
    /// here; it may live outside the agent home or be shared.
    fn plaintext_copy(&self) -> Result<Option<PlaintextCopy>> {
        let metadata = match std::fs::symlink_metadata(&self.plaintext) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(SecretsError::io(&self.plaintext, e)),
        };
        if metadata.file_type().is_symlink() {
            let target = dunce::canonicalize(&self.plaintext)
                .or_else(|_| std::fs::read_link(&self.plaintext))
                .map_err(|e| SecretsError::io(&self.plaintext, e))?;
            return Ok(Some(PlaintextCopy::LinkTarget(target)));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() > 1 {
                return Ok(Some(PlaintextCopy::OtherNames(metadata.nlink() - 1)));
            }
        }
        Ok(None)
    }

    fn corrupt(&self, detail: String) -> SecretsError {
        SecretsError::Corrupt {
            path: self.path.clone(),
            detail,
        }
    }
}

impl Backend for KeychainBackend {
    fn kind(&self) -> StoreKind {
        StoreKind::Keychain
    }

    fn read(&self) -> Result<Credentials> {
        if path_exists(&self.plaintext)? {
            let lock = StoreLock::acquire(&self.home)?;
            return Ok(self.read_locked(&lock)?.into_document());
        }
        match self.load()? {
            Loaded::Missing => Ok(Credentials::default()),
            Loaded::Document(document) => Ok(document),
            // Set aside now, not at the next write: the sign-in that would write first reads the
            // store, so a read that kept failing would block the only way out.
            Loaded::KeyGone => {
                let lock = StoreLock::acquire(&self.home)?;
                Ok(self.read_locked(&lock)?.into_document())
            }
        }
    }

    fn read_for_update(&self, lock: &StoreLock) -> Result<ForUpdate> {
        Ok(match self.read_locked(lock)? {
            Moved::Done(document) => ForUpdate::Ready(document),
            Moved::Busy { refresh_lock, .. } => ForUpdate::RefreshBusy(refresh_lock),
        })
    }

    fn write(&self, credentials: &Credentials, lock: &StoreLock) -> Result<()> {
        let current = self.envelope()?;
        let key = match &current {
            Some(_) => self.key_of_the_file(lock)?,
            // A key held from before may be one another process found gone when it set the file
            // aside; a file sealed with it would be set aside again by the next process.
            None => match self.key.fetch_from_os()? {
                Some(key) => key,
                None => self.key.create(lock)?,
            },
        };
        let generation = current.map_or(1, |(envelope, _)| envelope.generation.wrapping_add(1));
        self.seal(&key, generation, credentials)
    }

    fn set_aside(&self) -> Option<PathBuf> {
        self.set_aside.lock().clone()
    }

    /// The file names the key item of the home it was written in, which is not this one after the
    /// home moved. Its document is opened with that item's key and sealed again with this home's
    /// key (an add-only new item after an explicit `NotFound`). The other item is left in place:
    /// a copy of the old home may still use it.
    fn rekey(&self, lock: &StoreLock) -> Result<Rekeyed> {
        let Some((envelope, _)) = self.envelope_of_any_account()? else {
            return Ok(Rekeyed::NoStore);
        };
        if envelope.account == self.key.account() {
            return Ok(Rekeyed::AlreadyCurrent);
        }
        if !is_key_account(&envelope.account) {
            return Err(self.corrupt("the file names no key item of this program".to_owned()));
        }
        let old_key = self
            .key
            .for_account(&envelope.account)
            .fetch_from_os()?
            .ok_or_else(|| SecretsError::MovedKeyMissing {
                enc: self.path.clone(),
            })?;
        let document = enc::open(&old_key, &envelope.account, &envelope)
            .map_err(|detail| self.corrupt(detail))?;
        drop(old_key);
        let key = match self.key.fetch_from_os()? {
            Some(key) => key,
            None => self.key.create(lock)?,
        };
        self.seal(&key, envelope.generation.wrapping_add(1), &document)?;
        tracing::info!(
            path = %self.path.display(),
            "credentials: sealed the encrypted store with the key item of this agent home"
        );
        Ok(Rekeyed::Rekeyed)
    }

    fn forget_encrypted(&self) {
        *self.cache.lock() = None;
        *self.set_aside.lock() = None;
    }
}

impl KeychainBackend {
    /// The key to seal the next write of the existing file with, asked of the OS store under the
    /// lock. A held key alone is not enough: if the item was deleted, a file sealed with it is set
    /// aside by the next process, and the write would be lost after it was acknowledged.
    fn key_of_the_file(&self, lock: &StoreLock) -> Result<DataKey> {
        // Taken first: a `NotFound` answer drops the held key.
        let held = self.key.held();
        let reset = || SecretsError::Reset {
            enc: self.path.clone(),
        };
        match self.key.fetch_from_os() {
            Ok(Some(key)) => Ok(key),
            // The item is gone, and this process holds the only copy of the key that opens the
            // file: add it back so the file and this write stay readable.
            Ok(None) => {
                let held = held.ok_or_else(reset)?;
                let restored = self.key.restore(lock, held.clone())?;
                if restored.as_bytes() != held.as_bytes() {
                    return Err(reset());
                }
                tracing::warn!(
                    "credentials: the keychain item of the encrypted store was deleted; added it back"
                );
                Ok(restored)
            }
            // A background refresh while the keychain is locked must not lose a rotated token.
            Err(
                e @ (SecretsError::Locked
                | SecretsError::TimedOut { .. }
                | SecretsError::KeyStore { .. }),
            ) => held.ok_or(e),
            Err(e) => Err(e),
        }
    }

    /// Seal `credentials` as write number `generation` and replace the file. Only callable with
    /// the store lock held.
    fn seal(&self, key: &DataKey, generation: u64, credentials: &Credentials) -> Result<()> {
        let envelope = enc::seal(key, self.key.account(), generation, credentials)
            .map_err(|detail| invalid_data(&self.path, detail))?;
        let text = envelope
            .to_json()
            .map_err(|e| invalid_data(&self.path, e.to_string()))?;
        xai_grok_config::fs_atomic::write_user_file_atomically(&self.path, &text, Some(0o600))
            .map_err(|e| SecretsError::io(&self.path, e))?;
        let metadata =
            std::fs::metadata(&self.path).map_err(|e| SecretsError::io(&self.path, e))?;
        *self.cache.lock() = Some(Cached {
            stamp: Stamp {
                generation,
                modified: metadata.modified().ok(),
                len: metadata.len(),
            },
            document: credentials.clone(),
        });
        Ok(())
    }
}

fn path_exists(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(SecretsError::io(path, e)),
    }
}

fn invalid_data(path: &Path, detail: String) -> SecretsError {
    SecretsError::io(path, std::io::Error::new(ErrorKind::InvalidData, detail))
}
