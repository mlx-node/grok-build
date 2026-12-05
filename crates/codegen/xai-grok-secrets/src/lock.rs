//! `$GROK_HOME/credentials.lock`: held across every read-modify-write of the store, on every OS.
//! A lock that cannot be taken fails the write; there is no unlocked path.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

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
/// How long an update waits in all for file-store refreshes of `credentials.json` entries to save.
pub(crate) const FILE_STORE_SAVE_WAIT: Duration = REFRESH_WAIT;
const REFRESH_POLL: Duration = Duration::from_millis(50);

/// Held from loading an OAuth entry through its token refresh and save, so two processes never
/// spend one rotating refresh token twice. Released on drop.
#[derive(Debug)]
pub struct RefreshLock {
    /// Only on the file store, whose save goes into `credentials.json`: the keychain store's move
    /// of that file waits for it. A keychain-store save goes into the encrypted store, so the move
    /// never waits for one; it could not, since two keychain-store refreshes would each wait for
    /// the other while holding their own.
    _file_store_save: Option<LockedFile>,
    _refresh: LockedFile,
}

impl RefreshLock {
    pub(crate) fn acquire(home: &Path, oauth_key: &str, saves_to_file_store: bool) -> Result<Self> {
        let wait = LockOptions::new().with_poll(REFRESH_WAIT, REFRESH_POLL);
        let refresh = lock_file(&refresh_lock_path(home, oauth_key)?, &wait)?;
        let file_store_save = if saves_to_file_store {
            Some(lock_file(
                &file_store_save_lock_path(home, oauth_key)?,
                &wait,
            )?)
        } else {
            None
        };
        Ok(Self {
            _file_store_save: file_store_save,
            _refresh: refresh,
        })
    }
}

impl RefreshLock {
    /// The refresh lock of `oauth_key` alone, waiting at most `wait` for a refresh in flight: held
    /// by a removal of the entry, so no refresh of it loads, runs or saves meanwhile. The removal
    /// saves nothing into `credentials.json`, so it takes no file-store save lock.
    pub(crate) fn acquire_for_removal(
        home: &Path,
        oauth_key: &str,
        wait: Duration,
    ) -> Result<Self> {
        let refresh = lock_file(
            &refresh_lock_path(home, oauth_key)?,
            &LockOptions::new().with_poll(wait, REFRESH_POLL),
        )?;
        Ok(Self {
            _file_store_save: None,
            _refresh: refresh,
        })
    }
}

/// Whether a file-store refresh of one entry may still save into `credentials.json`.
#[derive(Debug)]
pub(crate) enum FileStoreSave {
    /// None is in flight; none starts while this is held.
    Held(LockedFile),
    /// One is in flight; the path of its lock file.
    Pending(PathBuf),
}

/// Take, without waiting, the lock a file-store refresh of `oauth_key` holds until its save.
pub(crate) fn try_hold_file_store_save(home: &Path, oauth_key: &str) -> Result<FileStoreSave> {
    let path = file_store_save_lock_path(home, oauth_key)?;
    match lock_file(&path, &LockOptions::new()) {
        Ok(file) => Ok(FileStoreSave::Held(file)),
        Err(LockError::Contended { .. }) => Ok(FileStoreSave::Pending(path)),
        Err(e) => Err(e.into()),
    }
}

/// Wait until no one holds the lock at `path`, for what is left of `wait` counted from `started`;
/// past it, a busy lock error. Nothing stays held.
pub(crate) fn wait_for_file_store_save(
    path: &Path,
    started: Instant,
    wait: Duration,
) -> Result<()> {
    let remaining = wait.saturating_sub(started.elapsed());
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

fn refresh_lock_path(home: &Path, oauth_key: &str) -> Result<PathBuf> {
    in_refresh_lock_dir(home, refresh_lock_name(oauth_key))
}

fn file_store_save_lock_path(home: &Path, oauth_key: &str) -> Result<PathBuf> {
    in_refresh_lock_dir(home, format!("{}.file-store.lock", entry_hash(oauth_key)))
}

fn in_refresh_lock_dir(home: &Path, name: String) -> Result<PathBuf> {
    let dir = home.join(REFRESH_LOCK_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| SecretsError::io(&dir, e))?;
    Ok(dir.join(name))
}

pub(crate) fn refresh_lock_name(oauth_key: &str) -> String {
    format!("{}.lock", entry_hash(oauth_key))
}

/// The key holds the server URL, which can carry secrets; lock file names use a hash of it.
fn entry_hash(oauth_key: &str) -> String {
    let hex = blake3::hash(oauth_key.as_bytes()).to_hex();
    hex.get(..32).unwrap_or(hex.as_str()).to_owned()
}
