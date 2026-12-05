use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use super::{Backend, sync_parent_dir};
use crate::error::{Result, SecretsError};
use crate::linked::{Links, write_store_file};
use crate::lock::StoreLock;
use crate::model::Credentials;
use crate::select::StoreKind;
use crate::store::Rekeyed;
use crate::{ENCRYPTED_FILE, PLAINTEXT_FILE};

/// `$GROK_HOME/credentials.json`, mode 0600, replaced atomically.
#[derive(Debug)]
pub(crate) struct FileBackend {
    home: PathBuf,
    path: PathBuf,
    encrypted: PathBuf,
    /// The file store was asked for rather than picked by `auto`.
    explicit: bool,
}

impl FileBackend {
    pub(crate) fn new(home: &Path, explicit: bool) -> Self {
        Self {
            home: home.to_path_buf(),
            path: home.join(PLAINTEXT_FILE),
            encrypted: home.join(ENCRYPTED_FILE),
            explicit,
        }
    }

    /// Once `credentials.enc` exists this home uses the keychain store, which moved the entries of
    /// `credentials.json` into it: reading or writing the plaintext file would act on a copy no
    /// other process sees.
    fn refuse_beside_encrypted(&self) -> Result<()> {
        match std::fs::symlink_metadata(&self.encrypted) {
            Ok(_) => Err(SecretsError::StoreChanged {
                enc: self.encrypted.clone(),
                explicit: self.explicit,
            }),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(SecretsError::io(&self.encrypted, e)),
        }
    }
}

impl Backend for FileBackend {
    fn kind(&self) -> StoreKind {
        StoreKind::File
    }

    fn read(&self) -> Result<Credentials> {
        let document = read_plaintext(&self.path);
        // Checked after the read: a keychain process seals `credentials.enc` before it deletes
        // this file, so a document read while no encrypted store exists is still the current one,
        // and a file that is gone (or still there) beside it is the retired copy.
        self.refuse_beside_encrypted()?;
        Ok(document?.unwrap_or_default())
    }

    fn write(&self, credentials: &Credentials, _lock: &StoreLock) -> Result<()> {
        // Another process moved this home to the keychain store after this one pinned the file:
        // writing here would leave new secrets in plaintext beside the encrypted store.
        self.refuse_beside_encrypted()?;
        let bytes = credentials.to_json().map_err(|e| {
            SecretsError::io(&self.path, std::io::Error::new(ErrorKind::InvalidData, e))
        })?;
        let text = std::str::from_utf8(&bytes).map_err(|e| {
            SecretsError::io(&self.path, std::io::Error::new(ErrorKind::InvalidData, e))
        })?;
        write_store_file(&self.home, &self.path, text, Links::FollowInsideHome)?;
        sync_parent_dir(&self.path);
        Ok(())
    }

    fn rekey(&self, _lock: &StoreLock) -> Result<Rekeyed> {
        self.refuse_beside_encrypted()?;
        Ok(Rekeyed::NoStore)
    }
}

/// The plaintext document at `path`, `None` when there is none.
pub(crate) fn read_plaintext(path: &Path) -> Result<Option<Credentials>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(SecretsError::io(path, e)),
    };
    tighten_to_owner_only(path);
    Credentials::from_json(&bytes)
        .map(Some)
        .map_err(|detail| SecretsError::Corrupt {
            path: path.to_path_buf(),
            detail,
        })
}

/// A hand-copied file can arrive with group or world bits; reading it must not keep them.
fn tighten_to_owner_only(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(metadata) = std::fs::metadata(path) else {
            return;
        };
        if metadata.permissions().mode() & 0o077 == 0 {
            return;
        }
        if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            tracing::warn!(path = %path.display(), error = %e, "credentials: failed to make the file owner-only");
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}
