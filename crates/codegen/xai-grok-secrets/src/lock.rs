//! `$GROK_HOME/credentials.lock`: held across every read-modify-write of the store, on every OS.
//! A lock that cannot be taken fails the write; there is no unlocked path.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use xai_grok_file_lock::{LockError, LockOptions, LockedFile, lock_file};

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

/// The refresh lock files this process holds. A lock is per open file, so a second open of one
/// this process holds looks busy; the move of `credentials.json` checks here first, or a refresh
/// whose own load runs the move would wait on itself.
static HELD_HERE: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

/// Held from loading an OAuth entry through its token refresh and save, so two processes never
/// spend one rotating refresh token twice. Released on drop.
#[derive(Debug)]
pub struct RefreshLock {
    file: LockedFile,
}

impl RefreshLock {
    pub(crate) fn acquire(home: &Path, oauth_key: &str) -> Result<Self> {
        let path = refresh_lock_path(home, oauth_key)?;
        let file = lock_file(
            &path,
            &LockOptions::new().with_poll(REFRESH_WAIT, REFRESH_POLL),
        )?;
        Ok(Self::held(file))
    }

    /// The refresh lock of `oauth_key` unless another process holds it now. One this process
    /// holds is [`TryRefreshLock::HeldHere`]: its refresh saves into the store this process uses.
    pub(crate) fn try_acquire(home: &Path, oauth_key: &str) -> Result<TryRefreshLock> {
        let path = refresh_lock_path(home, oauth_key)?;
        if HELD_HERE.lock().contains(&path) {
            return Ok(TryRefreshLock::HeldHere);
        }
        match lock_file(&path, &LockOptions::new()) {
            Ok(file) => Ok(TryRefreshLock::Locked(Self::held(file))),
            Err(LockError::Contended { .. }) => Ok(TryRefreshLock::Busy(path)),
            Err(e) => Err(e.into()),
        }
    }

    /// Wait until no one holds the refresh lock at `path`, for what is left of [`REFRESH_WAIT`]
    /// counted from `started`; past it, a busy lock error. Nothing stays held.
    pub(crate) fn wait_free(path: &Path, started: Instant) -> Result<()> {
        let remaining = REFRESH_WAIT.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(LockError::Timeout {
                path: path.to_path_buf(),
                waited: started.elapsed(),
            }
            .into());
        }
        let file = lock_file(path, &LockOptions::new().with_poll(remaining, REFRESH_POLL))?;
        drop(file);
        Ok(())
    }

    fn held(file: LockedFile) -> Self {
        HELD_HERE.lock().insert(file.path().to_path_buf());
        Self { file }
    }
}

impl Drop for RefreshLock {
    /// Runs before the file is unlocked, so a later holder's entry is never the one removed.
    fn drop(&mut self) {
        HELD_HERE.lock().remove(self.file.path());
    }
}

/// What [`RefreshLock::try_acquire`] found.
#[derive(Debug)]
pub(crate) enum TryRefreshLock {
    Locked(RefreshLock),
    HeldHere,
    /// Another process is refreshing that entry; the path of its lock file.
    Busy(PathBuf),
}

fn refresh_lock_path(home: &Path, oauth_key: &str) -> Result<PathBuf> {
    let dir = home.join(REFRESH_LOCK_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| SecretsError::io(&dir, e))?;
    Ok(dir.join(refresh_lock_name(oauth_key)))
}

/// The key holds the server URL, which can carry secrets; the file name is a hash of it.
pub(crate) fn refresh_lock_name(oauth_key: &str) -> String {
    let hex = blake3::hash(oauth_key.as_bytes()).to_hex();
    let short = hex.get(..32).unwrap_or(hex.as_str());
    format!("{short}.lock")
}
