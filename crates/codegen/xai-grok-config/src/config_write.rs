//! The one way to write an agent `config.toml`, user or project: under the config lock, by
//! atomic replace, with mode 0600 (the file can hold literal secret values).
//!
//! ```text
//! ConfigWriteLock::acquire(<agent home>)   flock <agent home>/.config-init.lock (threads and processes)
//!   read_config(path, leaf)                bind the destination, then read it ("" when missing)
//!   lock.publish_to(path, &dest, text)     refuse if the path moved, temp 0600 + fsync + rename
//! ```

use std::io;
use std::path::Path;

use crate::fs_atomic::{
    BoundDest, bind_follow_destination, bind_slot_destination, require_same_bound_destination,
    write_atomically_bound,
};

#[cfg(test)]
#[path = "config_write_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "config_write_policy_tests.rs"]
mod policy_tests;

/// The lock file inside the agent home that every config read-modify-write holds.
pub const CONFIG_LOCK_FILE: &str = ".config-init.lock";

/// Every config file the agent writes ends up with this mode.
pub const CONFIG_FILE_MODE: u32 = 0o600;

const LOCK_ATTEMPTS: u32 = 50;
const LOCK_RETRY: std::time::Duration = std::time::Duration::from_millis(20);

/// Exclusive advisory lock over config read-modify-writes. Each holder opens the lock file anew,
/// so two threads of one process exclude each other as two processes do. Publishing a config
/// file takes a reference to it, so no write can skip it.
#[must_use = "the config lock is released when this is dropped"]
#[derive(Debug)]
pub struct ConfigWriteLock {
    _file: std::fs::File,
}

impl ConfigWriteLock {
    /// Take the lock of `agent_home`, waiting about one second; only contention is retried.
    pub fn acquire(agent_home: &Path) -> io::Result<ConfigWriteLock> {
        use fs2::FileExt as _;
        let _ = std::fs::create_dir_all(agent_home);
        let lock_path = agent_home.join(CONFIG_LOCK_FILE);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?;
        for _ in 0..LOCK_ATTEMPTS {
            match file.try_lock_exclusive() {
                Ok(()) => return Ok(ConfigWriteLock { _file: file }),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(LOCK_RETRY),
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("timed out waiting for {} after 1s", lock_path.display()),
        ))
    }

    /// Replace the file `dest` was bound to, if it is still that file, with `content`, mode 0600.
    pub fn publish(&self, dest: &BoundDest, content: &str) -> io::Result<()> {
        if let Some(parent) = dest.as_path().parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        write_atomically_bound(dest, content, Some(CONFIG_FILE_MODE))
    }

    /// [`Self::publish`], only if `slot` still resolves to `dest`.
    pub fn publish_to(&self, slot: &Path, dest: &BoundDest, content: &str) -> io::Result<()> {
        let dest = require_same_bound_destination(slot, dest)?;
        self.publish(&dest, content)
    }
}

/// What a write does with a symlink at the config path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigLeaf {
    /// Write the file the link points to (a dotfile-managed user config stays a link).
    Follow,
    /// Replace the link with a regular file (a project config another user may have planted).
    Replace,
}

impl ConfigLeaf {
    /// The user config follows its link when there is a user agent home, as every loader does.
    pub fn user() -> ConfigLeaf {
        if crate::user_grok_home().is_some() {
            ConfigLeaf::Follow
        } else {
            ConfigLeaf::Replace
        }
    }
}

/// Bind where a write of `path` lands.
pub fn bind_config(path: &Path, leaf: ConfigLeaf) -> io::Result<BoundDest> {
    match leaf {
        ConfigLeaf::Follow => bind_follow_destination(path),
        ConfigLeaf::Replace => bind_slot_destination(path),
    }
}

/// Bind `path`, then read it. A missing file reads as empty; any other read error is returned, so
/// an unreadable file is never overwritten.
pub fn read_config(path: &Path, leaf: ConfigLeaf) -> io::Result<(BoundDest, String)> {
    let dest = bind_config(path, leaf)?;
    let content = match std::fs::read_to_string(dest.as_path()) {
        Ok(content) => content,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    Ok((dest, content))
}

/// Lock `agent_home`, read `path`, and publish what `edit` returns (`None` leaves the file as it
/// is). Returns whether the file was written.
pub fn edit_config_file<E: From<io::Error>>(
    agent_home: &Path,
    path: &Path,
    leaf: ConfigLeaf,
    edit: impl FnOnce(&str) -> Result<Option<String>, E>,
) -> Result<bool, E> {
    let lock = ConfigWriteLock::acquire(agent_home)?;
    let (dest, content) = read_config(path, leaf)?;
    let Some(updated) = edit(&content)? else {
        return Ok(false);
    };
    lock.publish_to(path, &dest, &updated)?;
    Ok(true)
}
