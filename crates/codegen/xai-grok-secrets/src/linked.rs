//! A store file the agent replaces or deletes by name may be a link. The file the link shares is
//! never deleted here and is written only when it lies inside the agent home: it may be another
//! home's store, which only that home's lock guards, or be shared. A copy left behind is reported.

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

/// How [`write_store_file`] treats a link at the name it writes.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Links {
    /// Write through a link whose target is inside the agent home (a home laid out with links);
    /// replace any other link with the home's own file.
    FollowInsideHome,
    /// Replace any link with the home's own file.
    Replace,
}

/// Replace the store file `path` of the agent home `home` (canonical) with `contents`, mode 0600,
/// atomically. A link that is not written through is replaced, and the file it pointed at is left
/// as it was and named in a warning.
pub(crate) fn write_store_file(
    home: &Path,
    path: &Path,
    contents: &str,
    links: Links,
) -> Result<()> {
    let through = match links {
        // A dangling or looping link does not canonicalize and is replaced.
        Links::FollowInsideHome => dunce::canonicalize(path)
            .ok()
            .filter(|target| target != path && target.starts_with(home)),
        Links::Replace => None,
    };
    let left = match through {
        Some(_) => None,
        None => match other_copy(path)? {
            Some(OtherCopy::LinkTarget(target)) => Some(target),
            _ => None,
        },
    };
    let dest = through.as_deref().unwrap_or(path);
    xai_grok_config::fs_atomic::write_atomically(dest, contents, Some(0o600))
        .map_err(|e| SecretsError::io(path, e))?;
    if let Some(target) = left {
        tracing::warn!(
            link = %path.display(),
            target = %target.display(),
            "credentials: wrote this agent home's own store in place of the link; the file it \
             pointed at was left as it is"
        );
    }
    Ok(())
}
