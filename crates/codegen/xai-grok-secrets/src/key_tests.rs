use std::sync::Arc;
use std::time::{Duration, Instant};

use super::KeyFetcher;
use crate::error::SecretsError;
use crate::lock::StoreLock;
use crate::os::fake::FakeKeyStore;
use crate::os::{DataKey, KeyAdd, KeyRead};

const ACCOUNT: &str = "credentials-key:v1:aa";

fn fetcher(store: &Arc<FakeKeyStore>, wait: Duration) -> Arc<KeyFetcher> {
    KeyFetcher::new(store.clone(), ACCOUNT.to_owned(), wait)
}

#[test]
fn concurrent_callers_share_one_os_read_and_a_found_key_is_kept() {
    let store = FakeKeyStore::new();
    store.insert(ACCOUNT, DataKey::new([3; 32]));
    store.delay_reads(Duration::from_millis(150));
    let key = fetcher(&store, Duration::from_secs(5));
    let callers: Vec<_> = (0..8)
        .map(|_| {
            let key = key.clone();
            std::thread::spawn(move || key.read())
        })
        .collect();
    for caller in callers {
        assert!(matches!(caller.join().unwrap(), KeyRead::Found(k) if k.as_bytes() == &[3; 32]));
    }
    assert_eq!(store.reads(), 1);
    assert!(matches!(key.read(), KeyRead::Found(_)));
    assert_eq!(store.reads(), 1, "a found key is answered from memory");
}

#[test]
fn not_found_and_locked_are_asked_again_but_a_refusal_stands() {
    let store = FakeKeyStore::new();
    let key = fetcher(&store, Duration::from_secs(5));
    assert!(matches!(key.read(), KeyRead::NotFound));
    assert!(matches!(key.read(), KeyRead::NotFound));
    assert_eq!(store.reads(), 2);

    store.answer_reads(Some(KeyRead::Locked));
    assert!(matches!(key.read(), KeyRead::Locked));
    assert!(matches!(key.read(), KeyRead::Locked));
    assert_eq!(store.reads(), 4);

    store.answer_reads(Some(KeyRead::Denied));
    assert!(matches!(key.read(), KeyRead::Denied));
    store.answer_reads(None);
    store.insert(ACCOUNT, DataKey::new([1; 32]));
    assert!(matches!(key.read(), KeyRead::Denied));
    assert_eq!(store.reads(), 5, "no second prompt after a refusal");
}

#[test]
fn a_slow_store_times_out_and_later_callers_join_the_running_read() {
    let store = FakeKeyStore::new();
    store.insert(ACCOUNT, DataKey::new([5; 32]));
    store.delay_reads(Duration::from_millis(400));
    let key = fetcher(&store, Duration::from_millis(50));

    let started = Instant::now();
    assert!(matches!(key.read(), KeyRead::TimedOut));
    assert!(started.elapsed() < Duration::from_millis(350));
    assert!(matches!(key.read(), KeyRead::TimedOut));
    assert_eq!(store.reads(), 1, "the second caller joined the first read");

    std::thread::sleep(Duration::from_millis(500));
    assert!(matches!(key.read(), KeyRead::Found(k) if k.as_bytes() == &[5; 32]));
    assert!(key.fetch().unwrap().is_some());
    assert_eq!(store.reads(), 1);
}

#[test]
fn fetch_maps_states_to_typed_errors() {
    let store = FakeKeyStore::new();
    let key = fetcher(&store, Duration::from_secs(5));
    assert!(key.fetch().unwrap().is_none());
    for (answer, status) in [
        (KeyRead::Locked, "credentials_locked"),
        (
            KeyRead::Failed {
                detail: "OSStatus -1".to_owned(),
            },
            "credentials_error",
        ),
    ] {
        store.answer_reads(Some(answer));
        assert_eq!(key.fetch().unwrap_err().status(), status);
    }
    store.answer_reads(None);
    store.delay_reads(Duration::from_millis(300));
    let slow = fetcher(&store, Duration::from_millis(20));
    let err = slow.fetch().unwrap_err();
    assert!(matches!(err, SecretsError::TimedOut { .. }), "{err:?}");
    assert_eq!(err.status(), "credentials_locked");
}

/// macOS answers "locked" (`errSecInteractionNotAllowed`) also when the keychain may not show
/// its access prompt: an SSH login, no GUI session. Unlocking alone does not help there.
#[test]
fn a_locked_keychain_names_both_ways_out_on_macos() {
    let store = FakeKeyStore::new();
    store.answer_reads(Some(KeyRead::Locked));
    let err = fetcher(&store, Duration::from_secs(5)).fetch().unwrap_err();
    assert_eq!(err.status(), "credentials_locked");
    assert_eq!(err.reason(), None, "the status says it all");
    let expected = if cfg!(target_os = "macos") {
        "the system keychain is locked or cannot show its access prompt in this session; unlock \
         it (security unlock-keychain) or run mlx agent from the desktop session"
    } else {
        "the system keychain is locked; unlock it and try again"
    };
    assert_eq!(err.to_string(), expected);
}

#[test]
fn create_adds_once_and_uses_the_key_read_back() {
    let home = tempfile::tempdir().unwrap();
    let lock = StoreLock::acquire(home.path()).unwrap();
    let store = FakeKeyStore::new();
    let key = fetcher(&store, Duration::from_secs(5));
    let created = key.create(&lock).unwrap();
    assert_eq!(store.adds(), 1);
    assert_eq!(store.key(ACCOUNT).unwrap().as_bytes(), created.as_bytes());
    let reads = store.reads();
    assert!(matches!(key.read(), KeyRead::Found(k) if k.as_bytes() == created.as_bytes()));
    assert_eq!(store.reads(), reads, "the created key is kept");
}

#[test]
fn create_after_another_process_added_first_uses_its_key() {
    let home = tempfile::tempdir().unwrap();
    let lock = StoreLock::acquire(home.path()).unwrap();
    let store = FakeKeyStore::new();
    store.insert(ACCOUNT, DataKey::new([8; 32]));
    let key = fetcher(&store, Duration::from_secs(5));
    let used = key.create(&lock).unwrap();
    assert_eq!(used.as_bytes(), &[8; 32]);
    assert_eq!(
        store.key(ACCOUNT).unwrap().as_bytes(),
        &[8; 32],
        "never replaced"
    );
}

#[test]
fn a_failed_create_is_an_error_and_leaves_no_key() {
    let home = tempfile::tempdir().unwrap();
    let lock = StoreLock::acquire(home.path()).unwrap();
    for (answer, status) in [
        (KeyAdd::Locked, "credentials_locked"),
        (KeyAdd::Denied, "credentials_locked"),
        (
            KeyAdd::Failed {
                detail: "OSStatus -61".to_owned(),
            },
            "credentials_error",
        ),
    ] {
        let store = FakeKeyStore::new();
        store.answer_adds(Some(answer));
        let key = fetcher(&store, Duration::from_secs(5));
        assert_eq!(key.create(&lock).unwrap_err().status(), status);
        assert!(store.key(ACCOUNT).is_none());
        assert!(matches!(key.read(), KeyRead::NotFound));
    }
}

#[test]
fn a_reread_asks_the_os_and_drops_a_held_key_the_os_no_longer_has() {
    let store = FakeKeyStore::new();
    store.insert(ACCOUNT, DataKey::new([7; 32]));
    let key = fetcher(&store, Duration::from_secs(5));
    assert!(matches!(key.read(), KeyRead::Found(_)));
    assert_eq!(store.reads(), 1);

    store.answer_reads(Some(KeyRead::Locked));
    assert!(
        matches!(key.reread(), KeyRead::Locked),
        "a failed OS read is not answered with the held key"
    );
    assert!(
        matches!(key.read(), KeyRead::Found(k) if k.as_bytes() == &[7; 32]),
        "a failed OS read keeps the held key"
    );
    store.answer_reads(None);

    store.remove(ACCOUNT);
    assert!(matches!(key.reread(), KeyRead::NotFound));
    assert!(
        matches!(key.read(), KeyRead::NotFound),
        "the dropped key is not served again"
    );
    store.insert(ACCOUNT, DataKey::new([8; 32]));
    assert!(matches!(key.reread(), KeyRead::Found(k) if k.as_bytes() == &[8; 32]));
    let reads = store.reads();
    assert!(matches!(key.read(), KeyRead::Found(k) if k.as_bytes() == &[8; 32]));
    assert_eq!(store.reads(), reads, "the new key is held again");
}
