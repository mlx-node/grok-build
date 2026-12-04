//! A plaintext file the store deletes by name may be a link. The delete then leaves the contents
//! in the file the link shares; that copy is reported, never deleted here: it may live outside the
//! agent home or be shared.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::error::{Result, SecretsError};

/// Where the contents of a deleted name stay.
pub(crate) enum OtherCopy {
    /// The name is a symbolic link to this file.
    LinkTarget(PathBuf),
    /// The name is a hard link; this many other names hold the same file.
    #[cfg(unix)]
    OtherNames(u64),
}

/// The copy that deleting `path` leaves behind. Asked before the delete: once a link is gone,
/// nothing names the file it pointed at.
pub(crate) fn other_copy(path: &Path) -> Result<Option<OtherCopy>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(SecretsError::io(path, e)),
    };
    if metadata.file_type().is_symlink() {
        let target = dunce::canonicalize(path)
            .or_else(|_| std::fs::read_link(path))
            .map_err(|e| SecretsError::io(path, e))?;
        return Ok(Some(OtherCopy::LinkTarget(target)));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() > 1 {
            return Ok(Some(OtherCopy::OtherNames(metadata.nlink() - 1)));
        }
    }
    Ok(None)
}
