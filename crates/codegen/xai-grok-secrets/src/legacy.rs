//! The OAuth file older agents wrote, `$GROK_HOME/mcp_credentials.json`. Its tokens are never
//! read: the first store open of a process deletes it, and the store reports the reset once.

use std::io::ErrorKind;
use std::path::Path;

use crate::error::{Result, SecretsError};
use crate::lock::StoreLock;

/// File name of the old plaintext OAuth store inside the agent home.
pub const LEGACY_OAUTH_FILE: &str = "mcp_credentials.json";

/// What the agent tells the user once after it deleted [`LEGACY_OAUTH_FILE`].
pub const LEGACY_RESET_NOTICE: &str =
    "MCP sign-ins were reset by the credential store change; sign in again.";

/// Delete the old OAuth file under the store lock. `true` when this call deleted it.
pub(crate) fn remove_legacy_oauth_file(home: &Path) -> Result<bool> {
    let path = home.join(LEGACY_OAUTH_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(SecretsError::io(&path, e)),
    }
    let _lock = StoreLock::acquire(home)?;
    match std::fs::remove_file(&path) {
        Ok(()) => {
            tracing::warn!(path = %path.display(), "{LEGACY_RESET_NOTICE}");
            Ok(true)
        }
        // Another process deleted it first and reports the reset itself.
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(SecretsError::io(&path, e)),
    }
}
