use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use xai_grok_config::CredentialStoreSetting;
use xai_grok_file_lock::LockError;
use zeroize::Zeroizing;

use super::{CredentialStore, Inner, open_at};
use crate::backend::{Backend, MemoryBackend};
use crate::error::SecretsError;
use crate::lock::{LOCK_FILE, StoreLock};
use crate::model::{OAuthEntry, StoredValue};
use crate::select::{Selection, SelectionReason, StoreKind, UnavailableReason};
use crate::{ENCRYPTED_FILE, PLAINTEXT_FILE};

fn value(text: &str) -> StoredValue {
    StoredValue {
        value: Zeroizing::new(text.to_owned()),
        origin: "user".to_owned(),
        server: "github".to_owned(),
        dest: "https://api.github.com:443".to_owned(),
        created_at: 1,
    }
}

fn file_store(home: &Path) -> CredentialStore {
    let store = open_at(home, CredentialStoreSetting::File).unwrap();
    assert_eq!(store.kind(), StoreKind::File);
    store
}

fn insert(store: &CredentialStore, id: &str, text: &str) -> Result<(), SecretsError> {
    store.update(|doc| {
        doc.values.insert(id.to_owned(), value(text));
        Ok::<_, SecretsError>(())
    })
}

#[test]
fn file_store_writes_an_owner_only_document_and_reads_it_back() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    assert!(store.load().unwrap().is_empty());

    insert(&store, "a", "secret-a").unwrap();
    let path = home.path().join(PLAINTEXT_FILE);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let doc = store.load().unwrap();
    assert_eq!(doc.values["a"].value.as_str(), "secret-a");
    assert!(home.path().join(LOCK_FILE).exists());
}

#[test]
fn an_update_that_changes_nothing_writes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let seen = store
        .update(|doc| Ok::<_, SecretsError>(doc.values.len()))
        .unwrap();
    assert_eq!(seen, 0);
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
}

#[test]
fn a_failing_update_writes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let err = store
        .update(|doc| {
            doc.values.insert("a".to_owned(), value("x"));
            Err::<(), _>(SecretsError::Denied)
        })
        .unwrap_err();
    assert!(matches!(err, SecretsError::Denied), "{err:?}");
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
}

#[test]
fn a_corrupt_document_is_an_error_and_is_never_overwritten() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(PLAINTEXT_FILE);
    std::fs::write(&path, b"{\"oauth\": {\"x:y\": {\"access_token\": \"tok").unwrap();
    let store = file_store(home.path());

    let err = store.load().unwrap_err();
    assert!(matches!(err, SecretsError::Corrupt { .. }), "{err:?}");
    assert!(!err.to_string().contains("tok"), "{err}");

    let err = insert(&store, "a", "secret-a").unwrap_err();
    assert!(matches!(err, SecretsError::Corrupt { .. }), "{err:?}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"{\"oauth\": {\"x:y\": {\"access_token\": \"tok"
    );
}

#[test]
fn a_file_store_refuses_to_write_beside_an_encrypted_store() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    std::fs::write(home.path().join(ENCRYPTED_FILE), b"{}").unwrap();
    let err = insert(&store, "a", "secret-a").unwrap_err();
    assert!(matches!(err, SecretsError::StoreChanged { .. }), "{err:?}");
    assert_eq!(err.status(), "credentials_store_changed");
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
}

#[test]
fn no_lock_means_no_write() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(LOCK_FILE)).unwrap();
    let store = file_store(home.path());
    let err = insert(&store, "a", "secret-a").unwrap_err();
    assert!(
        matches!(err, SecretsError::Lock(LockError::Open { .. })),
        "{err:?}"
    );
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
}

#[test]
fn an_update_waits_for_the_lock_holder() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let held = StoreLock::acquire(store.home()).unwrap();
    let writer = {
        let store = store.clone();
        std::thread::spawn(move || {
            let started = Instant::now();
            insert(&store, "a", "secret-a").unwrap();
            started.elapsed()
        })
    };
    std::thread::sleep(Duration::from_millis(300));
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
    drop(held);
    assert!(writer.join().unwrap() >= Duration::from_millis(250));
    assert!(store.load().unwrap().values.contains_key("a"));
}

#[test]
fn concurrent_updates_keep_every_entry() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let threads: Vec<_> = (0..4)
        .map(|t| {
            let store = store.clone();
            std::thread::spawn(move || {
                for i in 0..20 {
                    insert(&store, &format!("{t}-{i}"), "v").unwrap();
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(store.load().unwrap().values.len(), 80);
}

#[test]
fn a_home_keeps_its_first_selection_for_the_process() {
    let home = tempfile::tempdir().unwrap();
    let first = open_at(home.path(), CredentialStoreSetting::File).unwrap();
    assert_eq!(first.selection().reason, SelectionReason::Setting);
    let second = open_at(home.path(), CredentialStoreSetting::Auto).unwrap();
    assert_eq!(second.selection(), first.selection());

    insert(&first, "a", "secret-a").unwrap();
    assert!(second.load().unwrap().values.contains_key("a"));
}

#[test]
fn auto_in_a_test_process_uses_the_file() {
    let home = tempfile::tempdir().unwrap();
    let store = open_at(&home.path().join("auto"), CredentialStoreSetting::Auto).unwrap();
    let expected = if cfg!(any(target_os = "macos", target_os = "windows")) {
        UnavailableReason::NotBuilt
    } else {
        UnavailableReason::Platform
    };
    assert_eq!(
        store.selection(),
        Selection {
            kind: StoreKind::File,
            reason: SelectionReason::Unavailable(expected),
        }
    );
}

#[test]
fn explicit_keychain_in_a_test_process_is_an_error() {
    let home = tempfile::tempdir().unwrap();
    let err = open_at(&home.path().join("kc"), CredentialStoreSetting::Keychain).unwrap_err();
    assert!(
        matches!(err, SecretsError::KeychainUnavailable { .. }),
        "{err:?}"
    );
    assert!(
        err.to_string().contains("[credentials] store = \"file\""),
        "{err}"
    );
}

#[test]
fn memory_store_round_trips_under_the_lock() {
    let home = tempfile::tempdir().unwrap();
    let store = CredentialStore {
        inner: Arc::new(Inner {
            home: home.path().to_path_buf(),
            selection: Selection {
                kind: StoreKind::Memory,
                reason: SelectionReason::Env,
            },
            backend: Box::new(MemoryBackend::default()) as Box<dyn Backend>,
        }),
    };
    assert_eq!(store.kind(), StoreKind::Memory);
    store
        .update(|doc| {
            doc.oauth.insert(
                "s:https://x/".to_owned(),
                OAuthEntry::from_value(&serde_json::json!({"client_id": "c"})).unwrap(),
            );
            Ok::<_, SecretsError>(())
        })
        .unwrap();
    let doc = store.load().unwrap();
    assert_eq!(doc.oauth["s:https://x/"].json(), r#"{"client_id":"c"}"#);
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
}
