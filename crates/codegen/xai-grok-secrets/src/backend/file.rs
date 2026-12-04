use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use super::Backend;
use crate::error::{Result, SecretsError};
use crate::lock::StoreLock;
use crate::model::Credentials;
use crate::select::StoreKind;
use crate::{ENCRYPTED_FILE, PLAINTEXT_FILE};

/// `$GROK_HOME/credentials.json`, mode 0600, replaced atomically.
#[derive(Debug)]
pub(crate) struct FileBackend {
    path: PathBuf,
    encrypted: PathBuf,
}

impl FileBackend {
    pub(crate) fn new(home: &Path) -> Self {
        Self {
            path: home.join(PLAINTEXT_FILE),
            encrypted: home.join(ENCRYPTED_FILE),
        }
    }
}

impl Backend for FileBackend {
    fn kind(&self) -> StoreKind {
        StoreKind::File
    }

    fn read(&self) -> Result<Credentials> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Credentials::default()),
            Err(e) => return Err(SecretsError::io(&self.path, e)),
        };
        tighten_to_owner_only(&self.path);
        Credentials::from_json(&bytes).map_err(|detail| SecretsError::Corrupt {
            path: self.path.clone(),
            detail,
        })
    }

    fn write(&self, credentials: &Credentials, _lock: &StoreLock) -> Result<()> {
        // Another process moved this home to the keychain store after this one pinned the file:
        // writing here would leave new secrets in plaintext beside the encrypted store.
        match std::fs::symlink_metadata(&self.encrypted) {
            Ok(_) => {
                return Err(SecretsError::StoreChanged {
                    enc: self.encrypted.clone(),
                });
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(SecretsError::io(&self.encrypted, e)),
        }
        let bytes = credentials.to_json().map_err(|e| {
            SecretsError::io(&self.path, std::io::Error::new(ErrorKind::InvalidData, e))
        })?;
        let text = std::str::from_utf8(&bytes).map_err(|e| {
            SecretsError::io(&self.path, std::io::Error::new(ErrorKind::InvalidData, e))
        })?;
        xai_grok_config::fs_atomic::write_user_file_atomically(&self.path, text, Some(0o600))
            .map_err(|e| SecretsError::io(&self.path, e))
    }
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
