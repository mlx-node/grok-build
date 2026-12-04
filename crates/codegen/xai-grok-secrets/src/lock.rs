//! `$GROK_HOME/credentials.lock`: held across every read-modify-write of the store, on every OS.
//! A lock that cannot be taken fails the write; there is no unlocked path.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use xai_grok_file_lock::{LockOptions, LockedFile, lock_file};

use crate::error::{Result, SecretsError};

/// File name of the store lock inside the agent home.
pub const LOCK_FILE: &str = "credentials.lock";

/// Long enough to sit out another process's write (a keychain prompt included), short enough that
/// a wedged holder surfaces as an error instead of a hang.
const LOCK_WAIT: Duration = Duration::from_secs(30);
const LOCK_POLL: Duration = Duration::from_millis(20);

/// Proof that this thread holds the store lock. Released when it and every
/// [`StoreLock::keep_held`] copy are dropped.
#[derive(Debug)]
pub struct StoreLock {
    file: Arc<LockedFile>,
}

impl StoreLock {
    pub(crate) fn acquire(home: &Path) -> Result<Self> {
        std::fs::create_dir_all(home).map_err(|e| SecretsError::io(home, e))?;
        let file = lock_file(
            &home.join(LOCK_FILE),
            &LockOptions::new().with_poll(LOCK_WAIT, LOCK_POLL),
        )?;
        Ok(Self {
            file: Arc::new(file),
        })
    }

    /// Keep the lock held past this guard, for work that can outlive its caller.
    pub(crate) fn keep_held(&self) -> HeldStoreLock {
        HeldStoreLock {
            _file: Arc::clone(&self.file),
        }
    }
}

/// The store lock, held for as long as this lives.
pub(crate) struct HeldStoreLock {
    _file: Arc<LockedFile>,
}

/// Directory of the per-server OAuth refresh locks inside the agent home.
pub const REFRESH_LOCK_DIR: &str = "locks/mcp-refresh";

/// A token request is a network round trip; the holder may sit through slow IdP answers.
const REFRESH_WAIT: Duration = Duration::from_secs(60);
const REFRESH_POLL: Duration = Duration::from_millis(50);

/// Held from loading an OAuth entry through its token refresh and save, so two processes never
/// spend one rotating refresh token twice. Released on drop.
#[derive(Debug)]
pub struct RefreshLock {
    _file: LockedFile,
}

impl RefreshLock {
    pub(crate) fn acquire(home: &Path, oauth_key: &str) -> Result<Self> {
        let dir = home.join(REFRESH_LOCK_DIR);
        std::fs::create_dir_all(&dir).map_err(|e| SecretsError::io(&dir, e))?;
        let file = lock_file(
            &dir.join(refresh_lock_name(oauth_key)),
            &LockOptions::new().with_poll(REFRESH_WAIT, REFRESH_POLL),
        )?;
        Ok(Self { _file: file })
    }
}

/// The key holds the server URL, which can carry secrets; the file name is a hash of it.
pub(crate) fn refresh_lock_name(oauth_key: &str) -> String {
    let hex = blake3::hash(oauth_key.as_bytes()).to_hex();
    let short = hex.get(..32).unwrap_or(hex.as_str());
    format!("{short}.lock")
}
