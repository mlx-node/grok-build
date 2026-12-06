use std::path::Path;
use std::time::{Duration, Instant};

use xai_grok_config::CredentialStoreSetting;
use xai_grok_file_lock::LockError;
use zeroize::Zeroizing;

use super::{CredentialStore, open_at};
use crate::backend::MemoryBackend;
use crate::error::SecretsError;
use crate::legacy::{LEGACY_OAUTH_FILE, LEGACY_RESET_NOTICE};
use crate::lock::{LOCK_FILE, REFRESH_LOCK_DIR, RefreshLock, StoreLock, refresh_lock_name};
use crate::model::{OAuthEntry, StoredValue};
use crate::notice::StoreNotice;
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
    assert!(path.exists());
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
fn a_file_store_refuses_to_read_beside_an_encrypted_store() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    insert(&store, "a", "secret-a").unwrap();
    let encrypted = home.path().join(ENCRYPTED_FILE);
    std::fs::write(&encrypted, b"{}").unwrap();

    let err = store.load().unwrap_err();
    assert!(matches!(err, SecretsError::StoreChanged { .. }), "{err:?}");
    std::fs::remove_file(home.path().join(PLAINTEXT_FILE)).unwrap();
    let err = store.load().unwrap_err();
    assert!(
        matches!(err, SecretsError::StoreChanged { .. }),
        "a moved-away file does not read as an empty store: {err:?}"
    );

    std::fs::remove_file(&encrypted).unwrap();
    assert!(store.load().unwrap().is_empty());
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
    let expected = if !cfg!(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "linux"
    )) {
        UnavailableReason::Platform
    } else if cfg!(feature = "os-keychain") {
        UnavailableReason::NotAllowed
    } else {
        UnavailableReason::NotBuilt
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
    let store = CredentialStore::with_backend(
        home.path(),
        Selection {
            kind: StoreKind::Memory,
            reason: SelectionReason::Env,
        },
        Box::new(MemoryBackend::default()),
    );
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

#[test]
fn the_first_open_deletes_the_legacy_oauth_file_unread_and_reports_it_once() {
    let home = tempfile::tempdir().unwrap();
    let legacy = home.path().join(LEGACY_OAUTH_FILE);
    std::fs::write(&legacy, b"{\"s:https://x/\": {\"client_id\": \"c\"}}").unwrap();

    let store = file_store(home.path());
    assert!(!legacy.exists());
    assert!(
        store.load().unwrap().is_empty(),
        "its tokens are not absorbed"
    );
    assert!(
        home.path().join(LOCK_FILE).exists(),
        "deleted under the store lock"
    );
    let notices = store.take_notices();
    assert_eq!(notices, vec![StoreNotice::LegacyReset]);
    assert_eq!(notices[0].to_string(), LEGACY_RESET_NOTICE);
    assert_eq!(store.take_notices(), vec![], "reported once");

    // A file an old binary writes after the first open stays until the next process.
    std::fs::write(&legacy, b"{}").unwrap();
    let again = open_at(home.path(), CredentialStoreSetting::File).unwrap();
    assert_eq!(again.take_notices(), vec![]);
    assert!(legacy.exists());
}

/// Deleting the name of a linked legacy file leaves its tokens in the file it shares: the warning
/// and a notice for the user name that copy, which is never deleted here.
#[cfg(unix)]
#[test]
fn a_linked_legacy_oauth_file_names_the_copy_its_delete_leaves() {
    use crate::notice::{PlaintextCopy, PlaintextHeld};
    use crate::test_logs::warnings_of;

    const TOKEN: &str = "legacy-refresh-token-SENTINEL";
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("mcp_credentials.json");
    std::fs::write(&target, format!("{{\"s:https://x/\": \"{TOKEN}\"}}")).unwrap();
    std::os::unix::fs::symlink(&target, home.path().join(LEGACY_OAUTH_FILE)).unwrap();

    let (store, warnings) = warnings_of(|| file_store(home.path()));
    assert!(
        std::fs::symlink_metadata(home.path().join(LEGACY_OAUTH_FILE)).is_err(),
        "the link is gone"
    );
    assert!(std::fs::read_to_string(&target).unwrap().contains(TOKEN));
    let target = dunce::canonicalize(&target).unwrap();
    assert!(
        warnings.contains(&format!("remaining={}", target.display())),
        "the copy left behind is named: {warnings}"
    );
    assert!(!warnings.contains(TOKEN), "{warnings}");
    let notices = store.take_notices();
    assert_eq!(
        notices,
        vec![
            StoreNotice::LegacyReset,
            StoreNotice::PlaintextCopyLeft {
                held: PlaintextHeld::SignIns,
                copy: PlaintextCopy::At(target.clone()),
            },
        ]
    );
    assert_eq!(
        notices[1].to_string(),
        format!(
            "A plaintext copy of your MCP sign-ins remains at {}; delete it.",
            target.display()
        )
    );
    assert_eq!(store.take_notices(), vec![], "reported once");
}

/// Deleting the name of a hard-linked legacy file leaves its tokens under the file's other names:
/// the warning and a notice for the user say so.
#[test]
fn a_hard_linked_legacy_oauth_file_names_the_names_its_delete_leaves() {
    use crate::notice::{PlaintextCopy, PlaintextHeld};
    use crate::test_logs::warnings_of;

    const TOKEN: &str = "legacy-refresh-token-SENTINEL";
    let home = tempfile::tempdir().unwrap();
    let other_name = home.path().join("old-copy.json");
    std::fs::write(&other_name, TOKEN).unwrap();
    std::fs::hard_link(&other_name, home.path().join(LEGACY_OAUTH_FILE)).unwrap();
    let (store, warnings) = warnings_of(|| file_store(home.path()));
    assert!(!home.path().join(LEGACY_OAUTH_FILE).exists());
    assert!(other_name.exists());
    assert!(
        warnings.contains("other_names=1"),
        "the other name is reported: {warnings}"
    );
    let removed = dunce::canonicalize(home.path())
        .unwrap()
        .join(LEGACY_OAUTH_FILE);
    assert!(!warnings.contains(TOKEN), "{warnings}");
    let notices = store.take_notices();
    assert_eq!(
        notices,
        vec![
            StoreNotice::LegacyReset,
            StoreNotice::PlaintextCopyLeft {
                held: PlaintextHeld::SignIns,
                copy: PlaintextCopy::OtherNames {
                    of: removed.clone(),
                    names: 1,
                },
            },
        ]
    );
    assert_eq!(
        notices[1].to_string(),
        format!(
            "A plaintext copy of your MCP sign-ins remains under another name (a hard link) of \
             {}; delete it.",
            removed.display()
        )
    );
}

#[test]
fn an_open_with_no_legacy_file_has_no_notice() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    assert_eq!(store.take_notices(), vec![]);
    assert!(!home.path().join(LOCK_FILE).exists());
}

#[test]
fn a_legacy_file_that_cannot_be_deleted_fails_the_open_and_pins_nothing() {
    let home = tempfile::tempdir().unwrap();
    let legacy = home.path().join(LEGACY_OAUTH_FILE);
    std::fs::create_dir(&legacy).unwrap();
    std::fs::write(legacy.join("keep"), b"x").unwrap();
    let err = open_at(home.path(), CredentialStoreSetting::File).unwrap_err();
    assert!(matches!(err, SecretsError::Io { .. }), "{err:?}");

    std::fs::remove_dir_all(&legacy).unwrap();
    let store = file_store(home.path());
    assert_eq!(store.take_notices(), vec![]);
}

#[test]
fn a_refresh_lock_waits_for_the_holder_of_the_same_entry_only() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let held = store
        .lock_oauth_refresh("github:https://api.github.com/mcp")
        .unwrap();
    let path = home
        .path()
        .join(REFRESH_LOCK_DIR)
        .join(refresh_lock_name("github:https://api.github.com/mcp"));
    assert!(path.exists());
    assert!(
        !path.to_string_lossy().contains("github.com"),
        "the URL is hashed out of the file name"
    );

    let other = store.lock_oauth_refresh("linear:https://mcp.linear.app/mcp");
    assert!(other.is_ok(), "another entry is not blocked: {other:?}");

    let waiter = {
        let store = store.clone();
        std::thread::spawn(move || {
            let started = Instant::now();
            let _lock: RefreshLock = store
                .lock_oauth_refresh("github:https://api.github.com/mcp")
                .unwrap();
            started.elapsed()
        })
    };
    std::thread::sleep(Duration::from_millis(300));
    drop(held);
    assert!(waiter.join().unwrap() >= Duration::from_millis(250));
}

#[test]
fn a_removal_waits_a_bounded_time_for_a_refresh_of_its_entry() {
    const KEY: &str = "github:https://api.github.com/mcp";
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let refresh = store.lock_oauth_refresh(KEY).unwrap();

    let started = Instant::now();
    let err = store
        .lock_oauth_refresh_for_removal(KEY, Duration::from_millis(100))
        .unwrap_err();
    assert!(err.to_string().contains("timed out"), "{err}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the removal waited past its bound: {:?}",
        started.elapsed()
    );

    let waiter = {
        let store = store.clone();
        std::thread::spawn(move || {
            let started = Instant::now();
            let removal = store.lock_oauth_refresh_for_removal(KEY, Duration::from_secs(30));
            (started.elapsed(), removal.map(drop))
        })
    };
    std::thread::sleep(Duration::from_millis(300));
    drop(refresh);
    let (waited, removal) = waiter.join().unwrap();
    removal.unwrap();
    assert!(waited >= Duration::from_millis(250));

    let removal = store
        .lock_oauth_refresh_for_removal(KEY, Duration::from_secs(30))
        .unwrap();
    let started = Instant::now();
    let refresh = std::thread::spawn({
        let store = store.clone();
        move || store.lock_oauth_refresh(KEY).map(drop)
    });
    std::thread::sleep(Duration::from_millis(300));
    drop(removal);
    refresh.join().unwrap().unwrap();
    assert!(started.elapsed() >= Duration::from_millis(250));
}

/// A file-store write syncs the directory of `credentials.json` before the update returns, and a
/// sync the filesystem refuses is logged while the write stands.
#[cfg(unix)]
#[test]
fn a_file_store_write_syncs_its_directory_and_survives_a_refused_sync() {
    use std::sync::{Arc, Mutex};

    use crate::backend::with_dir_sync_hook;
    use crate::test_logs::warnings_of;

    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let file = home.path().join(PLAINTEXT_FILE);
    let synced = Arc::new(Mutex::new(Vec::new()));
    let seen = synced.clone();

    let (written, warnings) = warnings_of(|| {
        with_dir_sync_hook(
            move |dir, result| {
                let landed = std::fs::read_to_string(&file).unwrap().contains("secret-a");
                seen.lock()
                    .unwrap()
                    .push((dir.to_path_buf(), landed, result.is_ok()));
                Err(std::io::Error::other("directory sync refused"))
            },
            || insert(&store, "a", "secret-a"),
        )
    });

    written.unwrap();
    let home_dir = dunce::canonicalize(home.path()).unwrap();
    assert_eq!(
        *synced.lock().unwrap(),
        vec![(home_dir.clone(), true, true)]
    );
    assert!(
        warnings.contains("directory sync refused")
            && warnings.contains(&home_dir.display().to_string()),
        "{warnings}"
    );
    assert_eq!(store.load().unwrap().values["a"].value.as_str(), "secret-a");
}

/// Reading the file store makes `credentials.json` owner-only when it has group or world bits, as
/// every write leaves it: the name itself, a hard link (one file under several names), or a link
/// to a file inside the agent home. A link to a file outside the home is read and that file keeps
/// its permissions, as a write leaves it too: it may be another home's store or a file the user
/// shares.
#[cfg(unix)]
#[test]
fn a_read_makes_the_store_owner_only_but_never_a_linked_file_outside_the_home() {
    use std::os::unix::fs::PermissionsExt;

    use crate::model::Credentials;

    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let shared = |path: &Path| {
        let mut doc = Credentials::default();
        doc.values.insert("a".to_owned(), value("secret-a"));
        std::fs::write(path, &*doc.to_json().unwrap()).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    };
    let read = |home: &Path| {
        let doc = file_store(home).load().unwrap();
        assert_eq!(doc.values["a"].value.as_str(), "secret-a");
    };

    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("shared.json");
    shared(&target);
    std::os::unix::fs::symlink(&target, home.path().join(PLAINTEXT_FILE)).unwrap();
    read(home.path());
    assert_eq!(
        mode(&target),
        0o644,
        "the file outside the home is untouched"
    );

    let home = tempfile::tempdir().unwrap();
    let file = home.path().join(PLAINTEXT_FILE);
    shared(&file);
    read(home.path());
    assert_eq!(mode(&file), 0o600);

    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let other_name = outside.path().join("other-name.json");
    shared(&other_name);
    std::fs::hard_link(&other_name, home.path().join(PLAINTEXT_FILE)).unwrap();
    read(home.path());
    assert_eq!(
        mode(&other_name),
        0o600,
        "a hard link is the home's own file"
    );

    let home = tempfile::tempdir().unwrap();
    let managed = home.path().join("managed");
    std::fs::create_dir(&managed).unwrap();
    let target = managed.join(PLAINTEXT_FILE);
    shared(&target);
    std::os::unix::fs::symlink(&target, home.path().join(PLAINTEXT_FILE)).unwrap();
    read(home.path());
    assert_eq!(mode(&target), 0o600, "a link to a file inside the home");
}
