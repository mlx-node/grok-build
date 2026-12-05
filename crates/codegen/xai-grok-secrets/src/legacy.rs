//! The OAuth file older agents wrote, `$GROK_HOME/mcp_credentials.json`. Its tokens are never
//! read: the first store open of a process deletes it, and the store reports the reset once, and
//! where a plaintext copy stays when the deleted name was a link.

use std::io::ErrorKind;
use std::path::Path;

use crate::error::{Result, SecretsError};
use crate::linked::{OtherCopy, other_copy};
use crate::lock::StoreLock;
use crate::notice::{PlaintextCopy, PlaintextHeld, StoreNotice};

/// File name of the old plaintext OAuth store inside the agent home.
pub const LEGACY_OAUTH_FILE: &str = "mcp_credentials.json";

/// What the agent tells the user once after it deleted [`LEGACY_OAUTH_FILE`].
pub const LEGACY_RESET_NOTICE: &str =
    "MCP sign-ins were reset by the credential store change; sign in again.";

/// Delete the old OAuth file under the store lock. What to tell the user when this call deleted
/// it: the reset, and the plaintext copy its name shared, if any.
pub(crate) fn remove_legacy_oauth_file(home: &Path) -> Result<Vec<StoreNotice>> {
    let path = home.join(LEGACY_OAUTH_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(SecretsError::io(&path, e)),
    }
    let _lock = StoreLock::acquire(home)?;
    let copy = other_copy(&path)?;
    match std::fs::remove_file(&path) {
        Ok(()) => {
            match &copy {
                None => tracing::warn!(path = %path.display(), "{LEGACY_RESET_NOTICE}"),
                Some(OtherCopy::LinkTarget(target)) => tracing::warn!(
                    path = %path.display(),
                    remaining = %target.display(),
                    "{LEGACY_RESET_NOTICE} The removed name was a link; the file it pointed at \
                     still holds the old sign-ins in plaintext: delete it"
                ),
                #[cfg(unix)]
                Some(OtherCopy::OtherNames(other_names)) => tracing::warn!(
                    path = %path.display(),
                    other_names,
                    "{LEGACY_RESET_NOTICE} The file has other names (hard links) that still hold \
                     the old sign-ins in plaintext: delete them"
                ),
            }
            let mut notices = vec![StoreNotice::LegacyReset];
            notices.extend(copy.map(|copy| StoreNotice::PlaintextCopyLeft {
                held: PlaintextHeld::SignIns,
                copy: PlaintextCopy::of_removed(&path, copy),
            }));
            Ok(notices)
        }
        // Another process deleted it first and reports the reset itself.
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(SecretsError::io(&path, e)),
    }
}
