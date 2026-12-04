use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use super::{
    Request, Selection, SelectionReason, StoreKind, UnavailableReason, canonical_home, decide,
    env_request, is_under_any, is_under_temp_dir, os_availability,
};
use crate::error::SecretsError;
use crate::os::{DataKey, KeyAdd, KeyRead, OsKeyStore, Protection, key_account};

/// Answers every read with a fixed state and counts reads; never creates anything.
struct FakeStore {
    answer: fn() -> KeyRead,
    reads: AtomicU32,
}

impl FakeStore {
    fn new(answer: fn() -> KeyRead) -> Self {
        Self {
            answer,
            reads: AtomicU32::new(0),
        }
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

    fn protection(&self) -> Protection {
        Protection::Acl
    }
}

const ACCOUNT: &str = "credentials-key:v1:00";

fn pick(
    request: Request,
    availability: Result<&dyn OsKeyStore, UnavailableReason>,
    encrypted_exists: bool,
) -> Result<Selection, SecretsError> {
    decide(
        request,
        SelectionReason::Setting,
        availability,
        encrypted_exists,
        ACCOUNT,
    )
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
        assert!(
            matches!(&err, SecretsError::InvalidEnv { value } if value == bad),
            "{err:?}"
        );
    }
}

#[test]
fn availability_reasons_come_in_a_fixed_order() {
    let store = FakeStore::new(|| KeyRead::NotFound);
    let store: &dyn OsKeyStore = &store;
    let reason = |platform, linked: bool, allowed, temp| {
        os_availability(platform, linked.then_some(store), allowed, temp)
            .err()
            .map(UnavailableReason::as_str)
    };
    assert_eq!(reason(false, true, true, false), Some("platform"));
    assert_eq!(reason(true, false, true, true), Some("not-built"));
    assert_eq!(reason(true, true, false, true), Some("not-allowed"));
    assert_eq!(reason(true, true, true, true), Some("temp-home"));
    assert_eq!(reason(true, true, true, false), None);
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
    assert_eq!(store.reads.load(Ordering::SeqCst), 0);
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
        store.reads.load(Ordering::SeqCst),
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
    assert_eq!(store.reads.load(Ordering::SeqCst), 0);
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
        assert_eq!(store.reads.load(Ordering::SeqCst), 1);
    }
    let unreachable: [fn() -> KeyRead; 4] = [
        || KeyRead::Locked,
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
        assert_eq!(store.reads.load(Ordering::SeqCst), 1);
    }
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
