//! The data key of one agent home, fetched from the OS key store on a thread of its own.
//!
//! OS key store calls block, and on macOS a read can sit behind an unlock or access prompt for as
//! long as the user leaves it open. Every call therefore runs on a dedicated thread and the caller
//! waits at most [`KEY_WAIT`]; a read that outlives the wait keeps running, and later callers join
//! it instead of starting a second prompt.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use ring::rand::{SecureRandom, SystemRandom};
use zeroize::Zeroize;

use crate::error::{Result, SecretsError};
use crate::lock::StoreLock;
use crate::os::{DataKey, KeyAdd, KeyDelete, KeyRead, OsKeyStore};

#[cfg(test)]
#[path = "key_tests.rs"]
mod tests;

/// How long a caller waits for the OS key store before it counts as unreachable.
pub(crate) const KEY_WAIT: Duration = Duration::from_secs(8);

const THREAD_NAME: &str = "mlx-agent-keychain";

/// Single-flight access to the key item of one account.
pub(crate) struct KeyFetcher {
    store: Arc<dyn OsKeyStore>,
    account: String,
    wait: Duration,
    state: Mutex<State>,
    finished: Condvar,
}

#[derive(Default)]
struct State {
    /// Kept once seen, until an OS read answers `NotFound`.
    key: Option<DataKey>,
    /// The user or the system refused this process; asking again would repeat the prompt on
    /// every read, so the refusal stands until the process restarts.
    denied: bool,
    running: bool,
    /// Reads finished so far; a waiter is done once this moves past the value it saw.
    rounds: u64,
    last: Option<KeyRead>,
}

impl std::fmt::Debug for KeyFetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyFetcher")
            .field("account", &self.account)
            .field("wait", &self.wait)
            .finish_non_exhaustive()
    }
}

impl KeyFetcher {
    pub(crate) fn new(store: Arc<dyn OsKeyStore>, account: String, wait: Duration) -> Arc<Self> {
        Arc::new(Self {
            store,
            account,
            wait,
            state: Mutex::new(State::default()),
            finished: Condvar::new(),
        })
    }

    pub(crate) fn account(&self) -> &str {
        &self.account
    }

    /// A fetcher for another account's item in the same OS store, with the same wait.
    pub(crate) fn for_account(&self, account: &str) -> Arc<Self> {
        Self::new(Arc::clone(&self.store), account.to_owned(), self.wait)
    }

    /// The key item's state. Concurrent callers share one OS read; once found, the key is
    /// answered from memory.
    pub(crate) fn read(self: &Arc<Self>) -> KeyRead {
        self.read_from(false)
    }

    /// [`Self::read`], but asking the OS store even when a key is held: another process may have
    /// set the file aside and the item may be gone or hold a new key. Answers what the OS read
    /// found; a held key is never answered in place of a failed read.
    pub(crate) fn reread(self: &Arc<Self>) -> KeyRead {
        self.read_from(true)
    }

    fn read_from(self: &Arc<Self>, os: bool) -> KeyRead {
        let mut state = self.state.lock();
        if !os && let Some(key) = &state.key {
            return KeyRead::Found(key.clone());
        }
        if state.denied {
            return KeyRead::Denied;
        }
        let round = state.rounds;
        if !state.running {
            let this = Arc::clone(self);
            let spawned = std::thread::Builder::new()
                .name(THREAD_NAME.to_owned())
                .spawn(move || {
                    let read = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        this.store.read(&this.account)
                    }))
                    .unwrap_or_else(|_| KeyRead::Failed {
                        detail: "the key store read panicked".to_owned(),
                    });
                    this.finish(read);
                });
            if let Err(e) = spawned {
                return KeyRead::Failed {
                    detail: format!("cannot start the key store thread: {e}"),
                };
            }
            state.running = true;
        }
        let deadline = Instant::now() + self.wait;
        while state.rounds == round {
            if self.finished.wait_until(&mut state, deadline).timed_out() && state.rounds == round {
                return KeyRead::TimedOut;
            }
        }
        match (&state.key, &state.last) {
            (Some(key), _) if !os => KeyRead::Found(key.clone()),
            (_, Some(last)) => last.clone(),
            (_, None) => KeyRead::Failed {
                detail: "the key store read left no result".to_owned(),
            },
        }
    }

    fn finish(&self, read: KeyRead) {
        let mut state = self.state.lock();
        match &read {
            KeyRead::Found(key) => state.key = Some(key.clone()),
            KeyRead::NotFound => state.key = None,
            KeyRead::Denied => state.denied = true,
            KeyRead::Locked | KeyRead::NoSession | KeyRead::TimedOut | KeyRead::Failed { .. } => {}
        }
        state.last = Some(read);
        state.running = false;
        state.rounds = state.rounds.wrapping_add(1);
        self.finished.notify_all();
    }

    /// [`Self::read`] as a key, `None` for an explicit `NotFound`, or the error that makes the
    /// store unusable now.
    pub(crate) fn fetch(self: &Arc<Self>) -> Result<Option<DataKey>> {
        self.found(self.read())
    }

    /// [`Self::fetch`] through [`Self::reread`].
    pub(crate) fn fetch_from_os(self: &Arc<Self>) -> Result<Option<DataKey>> {
        self.found(self.reread())
    }

    /// The key this process holds from an earlier read, without asking the OS store.
    pub(crate) fn held(&self) -> Option<DataKey> {
        self.state.lock().key.clone()
    }

    /// Create the key item and return the key the store holds afterwards. Only for a caller that
    /// holds the store lock and has just seen `NotFound`: a failed read never leads here, so a
    /// key that exists is never replaced.
    pub(crate) fn create(self: &Arc<Self>, lock: &StoreLock) -> Result<DataKey> {
        self.add(lock, random_key()?)
    }

    /// Add `key` back after an explicit `NotFound`, with the same rules as [`Self::create`], and
    /// return the key the store holds afterwards: another process's item wins over `key`.
    pub(crate) fn restore(self: &Arc<Self>, lock: &StoreLock, key: DataKey) -> Result<DataKey> {
        self.add(lock, key)
    }

    fn add(self: &Arc<Self>, lock: &StoreLock, key: DataKey) -> Result<DataKey> {
        let store = Arc::clone(&self.store);
        let account = self.account.clone();
        // The add runs to its end even when the wait gives up, and holds the store lock until it
        // does: Windows and Linux adds check, then write. A writer let in early would have its new
        // key replaced after it sealed the file with it (Windows overwrites the item), or would
        // add a second item (the Secret Service has no add-only create).
        let held = lock.keep_held();
        let add = move || {
            let added = store.add(&account, &key);
            drop(held);
            added
        };
        match self.on_thread(add)? {
            // A duplicate means another process added the item first; its key is read below.
            KeyAdd::Added | KeyAdd::Duplicate => {}
            KeyAdd::Locked => return Err(SecretsError::Locked),
            KeyAdd::NoSession => return Err(SecretsError::NoSession),
            KeyAdd::Denied => return Err(SecretsError::Denied),
            KeyAdd::Failed { detail } => return Err(SecretsError::KeyStore { detail }),
        }
        // Read back past the single-flight read: a read that started before the add could still
        // answer `NotFound`. The key the store returns is the one used, whoever wrote it.
        let store = Arc::clone(&self.store);
        let account = self.account.clone();
        let read = self.on_thread(move || store.read(&account))?;
        match self.found(read)? {
            Some(key) => {
                self.state.lock().key = Some(key.clone());
                Ok(key)
            }
            None => Err(SecretsError::KeyStore {
                detail: "the new key item cannot be read back".to_owned(),
            }),
        }
    }

    /// Delete the key item. Only for a caller that holds the store lock and has already removed
    /// every file the key sealed. A held key is dropped whatever the OS answers, so this process
    /// never seals a new file with it.
    pub(crate) fn delete(self: &Arc<Self>, lock: &StoreLock) -> Result<KeyDelete> {
        let store = Arc::clone(&self.store);
        let account = self.account.clone();
        let held = lock.keep_held();
        let delete = move || {
            let deleted = store.delete(&account);
            drop(held);
            deleted
        };
        self.state.lock().key = None;
        self.on_thread(delete)
    }

    fn found(&self, read: KeyRead) -> Result<Option<DataKey>> {
        match read {
            KeyRead::Found(key) => Ok(Some(key)),
            KeyRead::NotFound => Ok(None),
            KeyRead::Locked => Err(SecretsError::Locked),
            KeyRead::NoSession => Err(SecretsError::NoSession),
            KeyRead::Denied => Err(SecretsError::Denied),
            KeyRead::TimedOut => Err(SecretsError::TimedOut { after: self.wait }),
            KeyRead::Failed { detail } => Err(SecretsError::KeyStore { detail }),
        }
    }

    /// Run one OS call on its own thread and wait for it up to [`Self::wait`].
    fn on_thread<T: Send + 'static>(&self, call: impl FnOnce() -> T + Send + 'static) -> Result<T> {
        let (sender, receiver) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(move || {
                let _ = sender.send(call());
            })
            .map_err(|e| SecretsError::KeyStore {
                detail: format!("cannot start the key store thread: {e}"),
            })?;
        match receiver.recv_timeout(self.wait) {
            Ok(value) => Ok(value),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err(SecretsError::TimedOut { after: self.wait })
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(SecretsError::KeyStore {
                detail: "the key store call panicked".to_owned(),
            }),
        }
    }
}

fn random_key() -> Result<DataKey> {
    let mut bytes = [0u8; 32];
    let filled = SystemRandom::new().fill(&mut bytes);
    let key = DataKey::new(bytes);
    bytes.zeroize();
    filled.map_err(|_| SecretsError::KeyStore {
        detail: "the system random source failed".to_owned(),
    })?;
    Ok(key)
}
