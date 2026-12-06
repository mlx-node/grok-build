use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::{
    Backing, Request, Selection, SelectionReason, StoreKind, UnavailableReason, canonical_home,
    decide, env_request, is_under_any, is_under_temp_dir, os_availability,
};
use crate::error::SecretsError;
use crate::key::KeyFetcher;
use crate::os::{DataKey, KeyAdd, KeyDelete, KeyRead, OsKeyStore, Protection, key_account};

/// Answers every read with a fixed state and counts reads; never creates anything.
struct FakeStore {
    answer: fn() -> KeyRead,
    reads: AtomicU32,
}

impl FakeStore {
    fn new(answer: fn() -> KeyRead) -> Arc<Self> {
        Arc::new(Self {
            answer,
            reads: AtomicU32::new(0),
        })
    }

    fn reads(&self) -> u32 {
        self.reads.load(Ordering::SeqCst)
    }
}

impl OsKeyStore for FakeStore {
    fn read(&self, account: &str) -> KeyRead {
        assert!(account.starts_with("credentials-key:v1:"), "{account}");
        self.reads.fetch_add(1, Ordering::SeqCst);
        (self.answer)()
    }

    fn add(&self, _account: &str, _key: &DataKey) -> KeyAdd {
        panic!("selection must never create a key");
    }

    fn delete(&self, _account: &str) -> KeyDelete {
        panic!("selection must never delete a key");
    }

    fn protection(&self) -> Protection {
        Protection::Acl
    }
}

const ACCOUNT: &str = "credentials-key:v1:00";

fn fetcher(store: &Arc<FakeStore>, wait: Duration) -> Arc<KeyFetcher> {
    KeyFetcher::new(store.clone(), ACCOUNT.to_owned(), wait)
}

fn pick(
    request: Request,
    availability: Result<&Arc<FakeStore>, UnavailableReason>,
    encrypted_exists: bool,
) -> Result<Selection, SecretsError> {
    decide(
        request,
        SelectionReason::Setting,
        availability.map(|store| fetcher(store, Duration::from_secs(5))),
        encrypted_exists,
    )
    .map(|(_, selection)| selection)
}

fn selected(kind: StoreKind, reason: SelectionReason) -> Selection {
    Selection { kind, reason }
}

#[test]
fn env_values_parse_and_empty_counts_as_unset() {
    assert_eq!(env_request(None).unwrap(), None);
    assert_eq!(env_request(Some(OsString::new())).unwrap(), None);
    assert_eq!(
        env_request(Some("keychain".into())).unwrap(),
        Some(Request::Keychain)
    );
    assert_eq!(
        env_request(Some("file".into())).unwrap(),
        Some(Request::File)
    );
    assert_eq!(
        env_request(Some("memory".into())).unwrap(),
        Some(Request::Memory)
    );
    for bad in ["auto", "FILE", " file"] {
        let err = env_request(Some(bad.into())).unwrap_err();
        assert!(matches!(err, SecretsError::InvalidEnv), "{err:?}");
    }
}

#[test]
fn an_invalid_env_value_is_never_echoed() {
    let sentinel = "ghp_SENTINEL_0123456789";
    let err = env_request(Some(sentinel.into())).unwrap_err();
    assert_eq!(err.status(), "credentials_error");
    assert!(err.to_string().contains(crate::STORE_ENV), "{err}");
    for text in [err.to_string(), format!("{err:?}")] {
        assert!(!text.contains(sentinel), "{text}");
    }
}

#[test]
fn availability_reasons_come_in_a_fixed_order() {
    let store: Arc<dyn OsKeyStore> = FakeStore::new(|| KeyRead::NotFound);
    let reason = |platform, linked: bool, allowed, temp| {
        os_availability(platform, linked.then(|| store.clone()), allowed, temp)
            .err()
            .map(UnavailableReason::as_str)
    };
    assert_eq!(reason(false, true, true, false), Some("platform"));
    assert_eq!(reason(true, false, true, true), Some("not-built"));
    assert_eq!(reason(true, true, false, true), Some("not-allowed"));
    assert_eq!(reason(true, true, true, true), Some("temp-home"));
    assert_eq!(reason(true, true, true, false), None);
}

/// Linux has the Secret Service: a build without `os-keychain` says so, not that the platform has
/// no keychain.
#[cfg(target_os = "linux")]
#[test]
fn linux_has_a_key_store_and_a_build_without_it_says_not_built() {
    assert_eq!(
        os_availability(crate::os::PLATFORM_HAS_KEY_STORE, None, true, false).err(),
        Some(UnavailableReason::NotBuilt)
    );
}

#[test]
fn file_and_memory_requests_never_touch_the_os_store() {
    let store = FakeStore::new(|| KeyRead::Locked);
    for (request, kind) in [
        (Request::File, StoreKind::File),
        (Request::Memory, StoreKind::Memory),
    ] {
        assert_eq!(
            pick(request, Ok(&store), true).unwrap(),
            selected(kind, SelectionReason::Setting)
        );
    }
    assert_eq!(store.reads(), 0);
}

#[test]
fn explicit_keychain_fails_instead_of_falling_to_the_file() {
    for reason in [
        UnavailableReason::Platform,
        UnavailableReason::NotBuilt,
        UnavailableReason::NotAllowed,
        UnavailableReason::TempHome,
    ] {
        let err = pick(Request::Keychain, Err(reason), false).unwrap_err();
        assert!(
            matches!(err, SecretsError::KeychainUnavailable { reason: r } if r == reason),
            "{err:?}"
        );
        assert_eq!(err.status(), "credentials_error");
    }
    let store = FakeStore::new(|| KeyRead::Locked);
    assert_eq!(
        pick(Request::Keychain, Ok(&store), false).unwrap(),
        selected(StoreKind::Keychain, SelectionReason::Setting)
    );
    assert_eq!(
        store.reads(),
        0,
        "the backend reports a locked keychain when it is used"
    );
}

#[test]
fn auto_without_an_os_store_uses_the_file_and_says_why() {
    for reason in [
        UnavailableReason::Platform,
        UnavailableReason::NotBuilt,
        UnavailableReason::NotAllowed,
        UnavailableReason::TempHome,
    ] {
        assert_eq!(
            pick(Request::Auto, Err(reason), true).unwrap(),
            selected(StoreKind::File, SelectionReason::Unavailable(reason))
        );
    }
}

#[test]
fn auto_with_an_encrypted_store_stays_on_the_keychain_without_probing() {
    let store = FakeStore::new(|| KeyRead::Denied);
    assert_eq!(
        pick(Request::Auto, Ok(&store), true).unwrap(),
        selected(StoreKind::Keychain, SelectionReason::Default)
    );
    assert_eq!(store.reads(), 0);
}

#[test]
fn auto_on_a_fresh_home_probes_once() {
    let reachable: [fn() -> KeyRead; 2] = [
        || KeyRead::NotFound,
        || KeyRead::Found(DataKey::new([7; 32])),
    ];
    for answer in reachable {
        let store = FakeStore::new(answer);
        assert_eq!(
            pick(Request::Auto, Ok(&store), false).unwrap(),
            selected(StoreKind::Keychain, SelectionReason::Default)
        );
        assert_eq!(store.reads(), 1);
    }
    let unreachable: [fn() -> KeyRead; 5] = [
        || KeyRead::Locked,
        || KeyRead::NoSession,
        || KeyRead::Denied,
        || KeyRead::TimedOut,
        || KeyRead::Failed {
            detail: "-25308".to_owned(),
        },
    ];
    for answer in unreachable {
        let store = FakeStore::new(answer);
        assert_eq!(
            pick(Request::Auto, Ok(&store), false).unwrap(),
            selected(StoreKind::File, SelectionReason::KeychainUnreachable)
        );
        assert_eq!(store.reads(), 1);
    }
}

#[test]
fn a_first_run_probe_that_hangs_falls_to_the_file_after_the_wait() {
    let store = FakeStore::new(|| {
        std::thread::sleep(Duration::from_millis(600));
        KeyRead::NotFound
    });
    let started = Instant::now();
    let (backing, selection) = decide(
        Request::Auto,
        SelectionReason::Setting,
        Ok(fetcher(&store, Duration::from_millis(50))),
        false,
    )
    .unwrap();
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(matches!(backing, Backing::File));
    assert_eq!(
        selection,
        selected(StoreKind::File, SelectionReason::KeychainUnreachable)
    );
}

#[test]
fn a_key_found_by_the_probe_is_handed_to_the_backend_and_never_read_again() {
    let store = FakeStore::new(|| KeyRead::Found(DataKey::new([7; 32])));
    let (backing, _) = decide(
        Request::Auto,
        SelectionReason::Setting,
        Ok(fetcher(&store, Duration::from_secs(5))),
        false,
    )
    .unwrap();
    let Backing::Keychain(key) = backing else {
        panic!("expected the keychain backend");
    };
    assert!(matches!(key.read(), KeyRead::Found(k) if k.as_bytes() == &[7; 32]));
    assert_eq!(
        store.reads(),
        1,
        "one OS read for probe and backend together"
    );
}

#[test]
fn canonical_home_is_stable_before_and_after_the_home_exists() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("not").join("yet");
    let before = canonical_home(&home).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let after = canonical_home(&home).unwrap();
    assert_eq!(before, after);
    assert_eq!(after, dunce::canonicalize(&home).unwrap());
    assert_eq!(
        key_account(&before),
        key_account(&after),
        "one home, one key item"
    );
}

#[test]
fn key_account_differs_per_home() {
    let a = key_account(Path::new("/Users/a/.mlx-agent"));
    let b = key_account(Path::new("/Users/b/.mlx-agent"));
    assert_ne!(a, b);
    assert_eq!(a.len(), "credentials-key:v1:".len() + 32);
}

#[test]
fn temp_guard_covers_tempdirs_and_skips_filesystem_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let home = canonical_home(&tmp.path().join("home")).unwrap();
    assert!(is_under_temp_dir(&home));

    let roots = [PathBuf::from("/srv/scratch")];
    assert!(is_under_any(Path::new("/srv/scratch/a/home"), &roots));
    assert!(!is_under_any(Path::new("/srv/scratchy/home"), &roots));
    assert!(
        !is_under_any(Path::new("/srv/home"), &[PathBuf::from("/")]),
        "TMPDIR=/ must not cover every home"
    );
}
