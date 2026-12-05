//! An in-memory OS key store for tests: real add-only semantics, scripted answers, call counts.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use parking_lot::Mutex;

use super::{DataKey, KeyAdd, KeyDelete, KeyRead, OsKeyStore, Protection};

#[derive(Default)]
pub(crate) struct FakeKeyStore {
    items: Mutex<HashMap<String, DataKey>>,
    /// Answered by the next reads, in order, before the items are looked at.
    read_script: Mutex<VecDeque<KeyRead>>,
    /// Answered by every read while set.
    read_state: Mutex<Option<KeyRead>>,
    add_state: Mutex<Option<KeyAdd>>,
    delete_state: Mutex<Option<KeyDelete>>,
    read_delay: Mutex<Duration>,
    /// The next add checks, waits this long, then writes over whatever is there (Windows
    /// `CredWriteW` after the absence check).
    add_gap: Mutex<Option<Duration>>,
    reads: AtomicU32,
    adds: AtomicU32,
}

impl FakeKeyStore {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn insert(&self, account: &str, key: DataKey) {
        self.items.lock().insert(account.to_owned(), key);
    }

    pub(crate) fn remove(&self, account: &str) {
        self.items.lock().remove(account);
    }

    pub(crate) fn key(&self, account: &str) -> Option<DataKey> {
        self.items.lock().get(account).cloned()
    }

    pub(crate) fn script_reads(&self, answers: impl IntoIterator<Item = KeyRead>) {
        self.read_script.lock().extend(answers);
    }

    pub(crate) fn answer_reads(&self, answer: Option<KeyRead>) {
        *self.read_state.lock() = answer;
    }

    pub(crate) fn answer_adds(&self, answer: Option<KeyAdd>) {
        *self.add_state.lock() = answer;
    }

    pub(crate) fn answer_deletes(&self, answer: Option<KeyDelete>) {
        *self.delete_state.lock() = answer;
    }

    pub(crate) fn delay_reads(&self, delay: Duration) {
        *self.read_delay.lock() = delay;
    }

    pub(crate) fn gap_next_add(&self, gap: Duration) {
        *self.add_gap.lock() = Some(gap);
    }

    pub(crate) fn reads(&self) -> u32 {
        self.reads.load(Ordering::SeqCst)
    }

    pub(crate) fn adds(&self) -> u32 {
        self.adds.load(Ordering::SeqCst)
    }
}

impl OsKeyStore for FakeKeyStore {
    fn read(&self, account: &str) -> KeyRead {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let delay = *self.read_delay.lock();
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        if let Some(answer) = self.read_script.lock().pop_front() {
            return answer;
        }
        if let Some(answer) = self.read_state.lock().clone() {
            return answer;
        }
        match self.items.lock().get(account) {
            Some(key) => KeyRead::Found(key.clone()),
            None => KeyRead::NotFound,
        }
    }

    fn add(&self, account: &str, key: &DataKey) -> KeyAdd {
        self.adds.fetch_add(1, Ordering::SeqCst);
        if let Some(answer) = self.add_state.lock().clone() {
            return answer;
        }
        let gap = self.add_gap.lock().take();
        if let Some(gap) = gap {
            if self.items.lock().contains_key(account) {
                return KeyAdd::Duplicate;
            }
            std::thread::sleep(gap);
            self.items.lock().insert(account.to_owned(), key.clone());
            return KeyAdd::Added;
        }
        let mut items = self.items.lock();
        if items.contains_key(account) {
            return KeyAdd::Duplicate;
        }
        items.insert(account.to_owned(), key.clone());
        KeyAdd::Added
    }

    fn delete(&self, account: &str) -> KeyDelete {
        if let Some(answer) = self.delete_state.lock().clone() {
            return answer;
        }
        match self.items.lock().remove(account) {
            Some(_) => KeyDelete::Deleted,
            None => KeyDelete::NotFound,
        }
    }

    fn protection(&self) -> Protection {
        Protection::Acl
    }
}
