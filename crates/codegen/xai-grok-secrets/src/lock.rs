//! `$GROK_HOME/credentials.lock`: held across every read-modify-write of the store, on every OS.
//! A lock that cannot be taken fails the write; there is no unlocked path.

use std::path::Path;
use std::time::Duration;

use xai_grok_file_lock::{LockOptions, LockedFile, lock_file};

use crate::error::{Result, SecretsError};

/// File name of the store lock inside the agent home.
pub const LOCK_FILE: &str = "credentials.lock";

/// Long enough to sit out another process's write (a keychain prompt included), short enough that
/// a wedged holder surfaces as an error instead of a hang.
const LOCK_WAIT: Duration = Duration::from_secs(30);
const LOCK_POLL: Duration = Duration::from_millis(20);

/// Proof that this thread holds the store lock. Released on drop.
#[derive(Debug)]
pub struct StoreLock {
    _file: LockedFile,
}

impl StoreLock {
    pub(crate) fn acquire(home: &Path) -> Result<Self> {
        std::fs::create_dir_all(home).map_err(|e| SecretsError::io(home, e))?;
        let file = lock_file(
            &home.join(LOCK_FILE),
            &LockOptions::new().with_poll(LOCK_WAIT, LOCK_POLL),
        )?;
        Ok(Self { _file: file })
    }
}
