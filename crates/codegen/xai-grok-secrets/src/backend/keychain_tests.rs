use std::path::Path;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use xai_grok_file_lock::{LockOptions, LockedFile, lock_file};
use zeroize::Zeroizing;

use super::KeychainBackend;
use crate::backend::FileBackend;
use crate::enc::Envelope;
use crate::error::SecretsError;
use crate::key::KeyFetcher;
use crate::lock::{REFRESH_LOCK_DIR, refresh_lock_name};
use crate::model::{Credentials, OAuthEntry, StoredValue};
use crate::notice::StoreNotice;
use crate::os::fake::FakeKeyStore;
use crate::os::{DataKey, KeyAdd, KeyRead, key_account};
use crate::select::{Selection, SelectionReason, StoreKind, canonical_home};
use crate::store::{CredentialStore, KEY_RESET_NOTICE};
use crate::test_logs::warnings_of;
use crate::{ENCRYPTED_FILE, PLAINTEXT_FILE};

const SECRET: &str = "lin_api_SECRET_0123456789";

/// One process's view of `home`: its own key fetcher and backend over the shared fake key store.
fn process(home: &Path, keys: &Arc<FakeKeyStore>) -> CredentialStore {
    process_with_wait(home, keys, Duration::from_secs(5))
}

fn process_with_wait(home: &Path, keys: &Arc<FakeKeyStore>, wait: Duration) -> CredentialStore {
    let home = canonical_home(home).unwrap();
    let key = KeyFetcher::new(keys.clone(), key_account(&home), wait);
    CredentialStore::with_backend(
        &home,
        Selection {
            kind: StoreKind::Keychain,
            reason: SelectionReason::Default,
        },
        Box::new(KeychainBackend::new(&home, key)),
    )
}

fn account(home: &Path) -> String {
    key_account(&canonical_home(home).unwrap())
}

fn put(store: &CredentialStore, id: &str, text: &str) -> Result<(), SecretsError> {
    store.update(|doc| {
        doc.values.insert(
            id.to_owned(),
            StoredValue {
                value: Zeroizing::new(text.to_owned()),
                origin: "user".to_owned(),
                server: "linear".to_owned(),
                dest: "https://mcp.linear.app:443".to_owned(),
                created_at: 1,
            },
        );
        Ok::<_, SecretsError>(())
    })
}

fn envelope(home: &Path) -> Envelope {
    Envelope::parse(&std::fs::read(home.join(ENCRYPTED_FILE)).unwrap()).unwrap()
}

#[test]
fn a_fresh_home_creates_one_key_on_the_first_write_and_seals_every_write() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let store = process(home.path(), &keys);

    assert!(store.load().unwrap().is_empty());
    assert_eq!(keys.reads(), 0, "no file, no key needed");

    put(&store, "a", SECRET).unwrap();
    assert_eq!(keys.adds(), 1);
    let path = home.path().join(ENCRYPTED_FILE);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains(SECRET), "{text}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let first = envelope(home.path());
    assert_eq!(first.account, account(home.path()));
    assert_eq!(first.generation, 1);
    assert!(!home.path().join(PLAINTEXT_FILE).exists());

    put(&store, "b", "second").unwrap();
    assert_eq!(envelope(home.path()).generation, 2);
    assert_eq!(keys.adds(), 1, "the key is made once");
    let doc = store.load().unwrap();
    assert_eq!(doc.values["a"].value.as_str(), SECRET);
    assert_eq!(doc.values["b"].value.as_str(), "second");
}

#[test]
fn another_process_reads_the_document_and_sees_later_writes() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let first = process(home.path(), &keys);
    let second = process(home.path(), &keys);

    put(&first, "a", SECRET).unwrap();
    assert_eq!(second.load().unwrap().values["a"].value.as_str(), SECRET);

    put(&second, "b", "from-second").unwrap();
    let seen = first.load().unwrap();
    assert_eq!(seen.values["b"].value.as_str(), "from-second");
    assert_eq!(seen.values.len(), 2);
    assert_eq!(keys.adds(), 1);
}

#[test]
fn a_file_from_another_home_is_moved_and_never_overwritten() {
    let keys = FakeKeyStore::new();
    let a = tempfile::tempdir().unwrap();
    put(&process(a.path(), &keys), "a", SECRET).unwrap();
    let b = tempfile::tempdir().unwrap();
    std::fs::copy(a.path().join(ENCRYPTED_FILE), b.path().join(ENCRYPTED_FILE)).unwrap();
    let before = std::fs::read(b.path().join(ENCRYPTED_FILE)).unwrap();

    let store = process(b.path(), &keys);
    let err = store.load().unwrap_err();
    assert!(matches!(err, SecretsError::Moved), "{err:?}");
    assert_eq!(err.status(), "credentials_moved");
    let err = put(&store, "x", "y").unwrap_err();
    assert!(matches!(err, SecretsError::Moved), "{err:?}");
    assert_eq!(
        std::fs::read(b.path().join(ENCRYPTED_FILE)).unwrap(),
        before
    );
    assert!(keys.key(&account(b.path())).is_none(), "no key made for b");
}

#[test]
fn a_tampered_file_is_corrupt_and_left_as_it_is() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    put(&process(home.path(), &keys), "a", SECRET).unwrap();
    let path = home.path().join(ENCRYPTED_FILE);
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let ct = value["ct"].as_str().unwrap().to_owned();
    let flipped = if ct.starts_with('A') { "B" } else { "A" };
    value["ct"] = format!("{flipped}{}", &ct[1..]).into();
    std::fs::write(&path, value.to_string()).unwrap();
    let before = std::fs::read(&path).unwrap();

    let store = process(home.path(), &keys);
    let err = store.load().unwrap_err();
    assert!(matches!(err, SecretsError::Corrupt { .. }), "{err:?}");
    assert!(!err.to_string().contains(SECRET), "{err}");
    let err = put(&store, "b", "x").unwrap_err();
    assert!(matches!(err, SecretsError::Corrupt { .. }), "{err:?}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn a_lost_key_sets_the_file_aside_on_the_first_read_and_reports_it_once() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    put(&process(home.path(), &keys), "old", SECRET).unwrap();
    let sealed = std::fs::read(home.path().join(ENCRYPTED_FILE)).unwrap();
    keys.remove(&account(home.path()));

    let store = process(home.path(), &keys);
    assert_eq!(store.take_notices(), vec![], "nothing was reset yet");
    assert!(
        store.load().unwrap().is_empty(),
        "a read starts the store empty, so a sign-in can follow"
    );
    let orphan = store
        .set_aside()
        .expect("the unreadable file was set aside");
    assert!(
        orphan
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("credentials.enc.orphan-"),
        "{orphan:?}"
    );
    assert_eq!(std::fs::read(&orphan).unwrap(), sealed);
    assert!(!home.path().join(ENCRYPTED_FILE).exists());
    let notices = store.take_notices();
    assert_eq!(notices, vec![StoreNotice::KeyReset]);
    assert_eq!(notices[0].to_string(), KEY_RESET_NOTICE);
    assert_eq!(store.take_notices(), vec![], "reported once");

    let other = process(home.path(), &keys);
    assert!(other.load().unwrap().is_empty());
    assert_eq!(
        other.set_aside(),
        None,
        "only one process sets the file aside"
    );
    assert_eq!(other.take_notices(), vec![]);

    put(&store, "new", "fresh").unwrap();
    assert_eq!(keys.adds(), 2, "a new key for the new file");
    let doc = process(home.path(), &keys).load().unwrap();
    assert!(!doc.values.contains_key("old"));
    assert_eq!(doc.values["new"].value.as_str(), "fresh");
}

#[test]
fn a_lost_key_found_by_an_update_sets_the_file_aside_before_writing() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    put(&process(home.path(), &keys), "old", SECRET).unwrap();
    let sealed = std::fs::read(home.path().join(ENCRYPTED_FILE)).unwrap();
    keys.remove(&account(home.path()));

    let store = process(home.path(), &keys);
    put(&store, "new", "fresh").unwrap();
    let orphan = store.set_aside().expect("set aside by the update");
    assert_eq!(std::fs::read(&orphan).unwrap(), sealed);
    assert_eq!(store.take_notices(), vec![StoreNotice::KeyReset]);
    let doc = process(home.path(), &keys).load().unwrap();
    assert!(!doc.values.contains_key("old"));
    assert_eq!(doc.values["new"].value.as_str(), "fresh");
}

#[test]
fn a_locked_denied_or_silent_keychain_is_an_error_and_never_creates_or_falls_back() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    put(&process(home.path(), &keys), "a", SECRET).unwrap();
    let sealed = std::fs::read(home.path().join(ENCRYPTED_FILE)).unwrap();

    for answer in [
        KeyRead::Locked,
        KeyRead::NoSession,
        KeyRead::Denied,
        KeyRead::TimedOut,
    ] {
        keys.answer_reads(Some(answer));
        let store = process(home.path(), &keys);
        let err = store.load().unwrap_err();
        assert_eq!(err.status(), "credentials_locked", "{err:?}");
        let err = put(&store, "b", "x").unwrap_err();
        assert_eq!(err.status(), "credentials_locked", "{err:?}");
    }
    keys.answer_reads(None);
    keys.delay_reads(Duration::from_millis(300));
    let store = process_with_wait(home.path(), &keys, Duration::from_millis(20));
    let err = store.load().unwrap_err();
    assert!(matches!(err, SecretsError::TimedOut { .. }), "{err:?}");

    assert_eq!(keys.adds(), 1);
    assert_eq!(
        std::fs::read(home.path().join(ENCRYPTED_FILE)).unwrap(),
        sealed
    );
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
}

#[test]
fn a_locked_keychain_on_a_fresh_home_writes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    keys.answer_reads(Some(KeyRead::Locked));
    let store = process(home.path(), &keys);
    let err = put(&store, "a", SECRET).unwrap_err();
    assert!(matches!(err, SecretsError::Locked), "{err:?}");
    assert_eq!(keys.adds(), 0, "a failed read never leads to a new key");
    assert!(!home.path().join(ENCRYPTED_FILE).exists());
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
}

#[test]
fn a_key_added_by_another_process_between_read_and_add_is_used() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let theirs = DataKey::new([4; 32]);
    keys.insert(&account(home.path()), theirs.clone());
    keys.script_reads([KeyRead::NotFound]);

    put(&process(home.path(), &keys), "a", SECRET).unwrap();
    assert_eq!(keys.adds(), 1);
    assert_eq!(
        keys.key(&account(home.path())).unwrap().as_bytes(),
        theirs.as_bytes(),
        "their key was not replaced"
    );
    let doc = process(home.path(), &keys).load().unwrap();
    assert_eq!(doc.values["a"].value.as_str(), SECRET);
}

#[test]
fn a_running_process_never_seals_a_new_file_with_a_key_the_keychain_lost() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let warm = process(home.path(), &keys);
    put(&warm, "old", SECRET).unwrap();
    assert!(warm.load().unwrap().values.contains_key("old"));
    keys.remove(&account(home.path()));

    let fresh = process(home.path(), &keys);
    assert!(fresh.load().unwrap().is_empty());
    assert!(fresh.set_aside().is_some());

    put(&warm, "late", "written-after-the-reset").unwrap();
    let key = keys
        .key(&account(home.path()))
        .expect("the write made a key the keychain holds");
    assert_eq!(envelope(home.path()).account, account(home.path()));
    let next = process(home.path(), &keys);
    let doc = next.load().unwrap();
    assert_eq!(
        doc.values["late"].value.as_str(),
        "written-after-the-reset",
        "a later process reads what the running one wrote"
    );
    assert_eq!(next.set_aside(), None, "nothing more to set aside");
    assert_eq!(
        keys.key(&account(home.path())).unwrap().as_bytes(),
        key.as_bytes()
    );
}

#[test]
fn a_running_process_reads_a_file_sealed_with_the_new_key_after_a_reset() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let warm = process(home.path(), &keys);
    put(&warm, "old", SECRET).unwrap();
    keys.remove(&account(home.path()));

    let fresh = process(home.path(), &keys);
    put(&fresh, "new", "from-the-fresh-process").unwrap();
    assert!(fresh.set_aside().is_some());

    let doc = warm.load().unwrap();
    assert_eq!(doc.values["new"].value.as_str(), "from-the-fresh-process");
    assert!(!doc.values.contains_key("old"));
    put(&warm, "more", "x").unwrap();
    let doc = process(home.path(), &keys).load().unwrap();
    assert_eq!(doc.values.len(), 2);
    assert_eq!(keys.adds(), 2);
}

#[test]
fn a_running_process_never_acknowledges_a_write_sealed_with_a_key_the_keychain_lost() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let warm = process(home.path(), &keys);
    put(&warm, "old", SECRET).unwrap();
    assert!(warm.load().unwrap().values.contains_key("old"));
    keys.remove(&account(home.path()));

    put(&warm, "rotated", "new-refresh-token").unwrap();
    assert_eq!(keys.adds(), 2, "the held key was added back");

    let cold = process(home.path(), &keys);
    let doc = cold.load().unwrap();
    assert_eq!(
        cold.set_aside(),
        None,
        "the acknowledged file must not be orphaned"
    );
    assert_eq!(doc.values["rotated"].value.as_str(), "new-refresh-token");
    assert_eq!(
        doc.values["old"].value.as_str(),
        SECRET,
        "restoring the held key keeps the old entries"
    );
}

#[test]
fn a_write_whose_restored_key_item_holds_another_key_is_reset_and_leaves_the_file() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let warm = process(home.path(), &keys);
    put(&warm, "old", SECRET).unwrap();
    let sealed = std::fs::read(home.path().join(ENCRYPTED_FILE)).unwrap();
    keys.insert(&account(home.path()), DataKey::new([9; 32]));
    keys.script_reads([KeyRead::NotFound]);

    let err = put(&warm, "rotated", "x").unwrap_err();
    assert!(matches!(err, SecretsError::Reset { .. }), "{err:?}");
    assert_eq!(err.status(), "credentials_reset");
    assert_eq!(
        std::fs::read(home.path().join(ENCRYPTED_FILE)).unwrap(),
        sealed
    );
    assert_eq!(
        keys.key(&account(home.path())).unwrap().as_bytes(),
        &[9; 32],
        "the other key item stays"
    );
}

#[test]
fn a_warm_write_keeps_the_held_key_while_the_keychain_is_locked_or_silent() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let warm = process_with_wait(home.path(), &keys, Duration::from_millis(100));
    put(&warm, "old", SECRET).unwrap();

    keys.answer_reads(Some(KeyRead::Locked));
    put(&warm, "while-locked", "rotated-1").unwrap();
    keys.answer_reads(Some(KeyRead::Failed {
        detail: "service down".to_owned(),
    }));
    put(&warm, "while-failing", "rotated-2").unwrap();
    keys.answer_reads(None);
    keys.delay_reads(Duration::from_millis(400));
    put(&warm, "while-silent", "rotated-3").unwrap();
    keys.delay_reads(Duration::ZERO);
    std::thread::sleep(Duration::from_millis(500));

    let doc = process(home.path(), &keys).load().unwrap();
    assert_eq!(doc.values.len(), 4);
    assert_eq!(doc.values["while-silent"].value.as_str(), "rotated-3");
    assert_eq!(keys.adds(), 1, "no key item was made or restored");
}

#[test]
fn a_warm_write_refused_by_the_keychain_fails_and_leaves_the_file() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let warm = process(home.path(), &keys);
    put(&warm, "old", SECRET).unwrap();
    let sealed = std::fs::read(home.path().join(ENCRYPTED_FILE)).unwrap();

    keys.answer_reads(Some(KeyRead::Denied));
    let err = put(&warm, "late", "x").unwrap_err();
    assert!(matches!(err, SecretsError::Denied), "{err:?}");
    assert_eq!(
        std::fs::read(home.path().join(ENCRYPTED_FILE)).unwrap(),
        sealed
    );
}

/// Windows adds a key item as "check it is absent, then write": a caller that stops waiting must
/// not let a second writer in before that write lands, or the late write replaces the key that
/// sealed the second writer's file.
#[test]
fn a_key_add_the_caller_stopped_waiting_for_keeps_the_store_lock_until_it_lands() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    keys.gap_next_add(Duration::from_millis(600));

    let impatient = process_with_wait(home.path(), &keys, Duration::from_millis(100));
    let err = put(&impatient, "a", SECRET).unwrap_err();
    assert!(matches!(err, SecretsError::TimedOut { .. }), "{err:?}");

    let second = process(home.path(), &keys);
    put(&second, "b", "from-the-second-writer").unwrap();
    std::thread::sleep(Duration::from_millis(700));

    let doc = process(home.path(), &keys)
        .load()
        .expect("the key item still opens the file");
    assert_eq!(doc.values["b"].value.as_str(), "from-the-second-writer");
    assert_eq!(keys.adds(), 1, "the second writer found the first key");
}

/// A process that pinned the file store for `home` before the keychain store was used there.
fn file_process(home: &Path) -> CredentialStore {
    let home = canonical_home(home).unwrap();
    CredentialStore::with_backend(
        &home,
        Selection {
            kind: StoreKind::File,
            reason: SelectionReason::Unavailable(crate::select::UnavailableReason::NotBuilt),
        },
        Box::new(FileBackend::new(&home, false)),
    )
}

fn sign_in(store: &CredentialStore, key: &str, received_at: u64, token: &str) {
    store
        .update(|doc| {
            doc.oauth
                .insert(key.to_owned(), oauth_entry(received_at, token));
            Ok::<_, SecretsError>(())
        })
        .unwrap();
}

fn oauth_entry(received_at: u64, token: &str) -> OAuthEntry {
    OAuthEntry::from_value(&serde_json::json!({
        "client_id": "c",
        "token_response": { "access_token": token, "token_type": "bearer" },
        "token_received_at": received_at,
    }))
    .unwrap()
}

fn access_token(doc: &Credentials, key: &str) -> String {
    doc.oauth[key].to_value::<serde_json::Value>().unwrap()["token_response"]["access_token"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn write_plaintext(home: &Path, doc: &Credentials) {
    std::fs::write(home.join(PLAINTEXT_FILE), &*doc.to_json().unwrap()).unwrap();
}

#[test]
fn the_file_store_moves_into_the_keychain_store_and_a_warm_file_process_is_fenced_off() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let file = file_process(home.path());
    sign_in(&file, "linear:https://mcp.linear.app/mcp", 100, SECRET);
    put(&file, "v", "value-from-the-file-store").unwrap();
    assert!(file.load().unwrap().values.contains_key("v"), "warm");
    let plaintext = home.path().join(PLAINTEXT_FILE);
    assert!(plaintext.exists());

    let keychain = process(home.path(), &keys);
    let doc = keychain.load().unwrap();
    assert_eq!(
        access_token(&doc, "linear:https://mcp.linear.app/mcp"),
        SECRET
    );
    assert_eq!(
        doc.values["v"].value.as_str(),
        "value-from-the-file-store",
        "values keep their ids"
    );
    assert!(!plaintext.exists(), "deleted after the move");
    let sealed = std::fs::read_to_string(home.path().join(ENCRYPTED_FILE)).unwrap();
    assert!(!sealed.contains(SECRET), "{sealed}");
    assert_eq!(keys.adds(), 1);

    let err = file.load().unwrap_err();
    assert!(matches!(err, SecretsError::StoreChanged { .. }), "{err:?}");
    assert_eq!(err.status(), "credentials_store_changed");
    let err = put(&file, "late", "never-in-plaintext").unwrap_err();
    assert!(matches!(err, SecretsError::StoreChanged { .. }), "{err:?}");
    assert!(
        !plaintext.exists(),
        "the retired file is never written again"
    );

    let doc = process(home.path(), &keys).load().unwrap();
    assert!(!doc.values.contains_key("late"));
    assert_eq!(doc.values.len(), 1);
    assert_eq!(doc.oauth.len(), 1);
}

#[test]
fn the_move_keeps_the_newer_token_of_each_server_and_runs_on_an_update_too() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let keychain = process(home.path(), &keys);
    sign_in(&keychain, "a:https://a/", 200, "a-sealed-200");
    sign_in(&keychain, "b:https://b/", 100, "b-sealed-100");
    let mut plaintext = Credentials::default();
    plaintext
        .oauth
        .insert("a:https://a/".to_owned(), oauth_entry(150, "a-plain-150"));
    plaintext
        .oauth
        .insert("b:https://b/".to_owned(), oauth_entry(300, "b-plain-300"));
    plaintext
        .oauth
        .insert("c:https://c/".to_owned(), oauth_entry(1, "c-plain"));
    write_plaintext(home.path(), &plaintext);

    put(&process(home.path(), &keys), "new", "added-by-the-update").unwrap();
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
    let doc = keychain.load().unwrap();
    assert_eq!(access_token(&doc, "a:https://a/"), "a-sealed-200");
    assert_eq!(access_token(&doc, "b:https://b/"), "b-plain-300");
    assert_eq!(access_token(&doc, "c:https://c/"), "c-plain");
    assert_eq!(doc.values["new"].value.as_str(), "added-by-the-update");
}

#[test]
fn a_move_that_cannot_seal_keeps_the_plaintext_file() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    sign_in(&file_process(home.path()), "s:https://s/", 1, SECRET);
    let plaintext = home.path().join(PLAINTEXT_FILE);
    let before = std::fs::read(&plaintext).unwrap();

    keys.answer_adds(Some(KeyAdd::Denied));
    let store = process(home.path(), &keys);
    let err = store.load().unwrap_err();
    assert!(matches!(err, SecretsError::Denied), "{err:?}");
    assert_eq!(std::fs::read(&plaintext).unwrap(), before);
    assert!(!home.path().join(ENCRYPTED_FILE).exists());

    keys.answer_adds(None);
    let doc = store.load().unwrap();
    assert_eq!(access_token(&doc, "s:https://s/"), SECRET);
    assert!(!plaintext.exists());
}

#[test]
fn a_move_repeated_after_a_crash_before_the_delete_writes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let file = file_process(home.path());
    sign_in(&file, "s:https://s/", 7, SECRET);
    let leftover = std::fs::read(home.path().join(PLAINTEXT_FILE)).unwrap();
    process(home.path(), &keys).load().unwrap();
    let sealed = std::fs::read(home.path().join(ENCRYPTED_FILE)).unwrap();
    std::fs::write(home.path().join(PLAINTEXT_FILE), &leftover).unwrap();

    let err = file.load().unwrap_err();
    assert!(
        matches!(err, SecretsError::StoreChanged { .. }),
        "a leftover plaintext file beside the encrypted store is not read: {err:?}"
    );

    let doc = process(home.path(), &keys).load().unwrap();
    assert_eq!(access_token(&doc, "s:https://s/"), SECRET);
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
    assert_eq!(
        std::fs::read(home.path().join(ENCRYPTED_FILE)).unwrap(),
        sealed
    );
}

#[test]
fn an_empty_plaintext_document_is_deleted_without_making_a_key() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    write_plaintext(home.path(), &Credentials::default());
    assert!(process(home.path(), &keys).load().unwrap().is_empty());
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
    assert!(!home.path().join(ENCRYPTED_FILE).exists());
    assert_eq!(keys.adds(), 0);
    assert_eq!(keys.reads(), 0);
}

#[test]
fn an_unreadable_plaintext_document_is_an_error_and_both_files_are_left_as_they_are() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let keychain = process(home.path(), &keys);
    put(&keychain, "a", "sealed").unwrap();
    let sealed = std::fs::read(home.path().join(ENCRYPTED_FILE)).unwrap();
    let plaintext = home.path().join(PLAINTEXT_FILE);
    std::fs::write(&plaintext, b"{\"oauth\": {\"x\": {\"access_token\": \"tok").unwrap();

    let err = keychain.load().unwrap_err();
    assert!(
        matches!(&err, SecretsError::Corrupt { path, .. } if path.ends_with(PLAINTEXT_FILE)),
        "{err:?}"
    );
    assert!(!err.to_string().contains("tok\""), "{err}");
    let err = put(&keychain, "b", "x").unwrap_err();
    assert!(matches!(err, SecretsError::Corrupt { .. }), "{err:?}");
    assert!(plaintext.exists());
    assert_eq!(
        std::fs::read(home.path().join(ENCRYPTED_FILE)).unwrap(),
        sealed
    );
}

#[test]
fn a_plaintext_store_beside_a_file_whose_key_is_gone_moves_into_the_new_file() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    put(
        &process(home.path(), &keys),
        "old",
        "sealed-with-the-lost-key",
    )
    .unwrap();
    keys.remove(&account(home.path()));
    let mut plaintext = Credentials::default();
    plaintext
        .oauth
        .insert("s:https://s/".to_owned(), oauth_entry(1, SECRET));
    write_plaintext(home.path(), &plaintext);

    let store = process(home.path(), &keys);
    let doc = store.load().unwrap();
    assert!(store.set_aside().is_some());
    assert!(!doc.values.contains_key("old"));
    assert_eq!(access_token(&doc, "s:https://s/"), SECRET);
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
    let doc = process(home.path(), &keys).load().unwrap();
    assert_eq!(access_token(&doc, "s:https://s/"), SECRET);
}

/// The refresh lock of `oauth_key` as another keychain-store process holds it.
fn hold_refresh_elsewhere(home: &Path, oauth_key: &str) -> LockedFile {
    let dir = canonical_home(home).unwrap().join(REFRESH_LOCK_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    lock_file(&dir.join(refresh_lock_name(oauth_key)), &LockOptions::new()).unwrap()
}

fn save_sign_in(store: &CredentialStore, key: &str, received_at: u64, token: &str) {
    store
        .update(|doc| {
            doc.oauth
                .insert(key.to_owned(), oauth_entry(received_at, token));
            Ok::<_, SecretsError>(())
        })
        .expect("the refresher's save lands");
}

const REFRESHED: &str = "linear:https://mcp.linear.app/mcp";

#[test]
fn a_read_during_a_file_process_refresh_moves_nothing_and_the_rotated_token_moves_later() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    sign_in(&file_process(home.path()), REFRESHED, 100, "rt1");
    let granted = Arc::new(Barrier::new(2));
    let read_done = Arc::new(Barrier::new(2));
    let refresher = {
        let home = home.path().to_path_buf();
        let (granted, read_done) = (Arc::clone(&granted), Arc::clone(&read_done));
        std::thread::spawn(move || {
            let file = file_process(&home);
            let refresh = file.lock_oauth_refresh(REFRESHED).unwrap();
            assert_eq!(access_token(&file.load().unwrap(), REFRESHED), "rt1");
            // The token endpoint answered: rt1 is spent, rt2 is the only live refresh token.
            granted.wait();
            read_done.wait();
            save_sign_in(&file, REFRESHED, 200, "rt2");
            drop(refresh);
        })
    };

    granted.wait();
    let keychain = process(home.path(), &keys);
    let seen = keychain.load().unwrap();
    let moved_during_the_refresh =
        home.path().join(ENCRYPTED_FILE).exists() || !home.path().join(PLAINTEXT_FILE).exists();
    read_done.wait();
    refresher.join().unwrap();
    assert_eq!(
        access_token(&seen, REFRESHED),
        "rt1",
        "a read still sees it"
    );
    assert!(!moved_during_the_refresh);

    let doc = keychain.load().unwrap();
    assert_eq!(access_token(&doc, REFRESHED), "rt2");
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
    let doc = process(home.path(), &keys).load().unwrap();
    assert_eq!(
        access_token(&doc, REFRESHED),
        "rt2",
        "the rotated token is in credentials.enc"
    );
}

#[test]
fn an_update_during_a_file_process_refresh_waits_for_its_save_then_moves() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let file = file_process(home.path());
    sign_in(&file, REFRESHED, 100, "rt1");
    let refresh = file.lock_oauth_refresh(REFRESHED).unwrap();
    assert_eq!(access_token(&file.load().unwrap(), REFRESHED), "rt1");

    let writer = {
        let keychain = process(home.path(), &keys);
        std::thread::spawn(move || put(&keychain, "v", "from-the-keychain-process"))
    };
    std::thread::sleep(Duration::from_millis(300));
    assert!(!writer.is_finished(), "the update waits for the refresh");
    assert!(!home.path().join(ENCRYPTED_FILE).exists());
    save_sign_in(&file, REFRESHED, 200, "rt2");
    drop(refresh);
    writer.join().unwrap().unwrap();

    let doc = process(home.path(), &keys).load().unwrap();
    assert_eq!(access_token(&doc, REFRESHED), "rt2");
    assert_eq!(doc.values["v"].value.as_str(), "from-the-keychain-process");
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
}

/// A file-store refresh that never saves: the update gives up at its bound with a busy lock error
/// and both files stay as they were.
#[test]
fn an_update_gives_up_on_a_file_process_refresh_that_never_saves() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let file = file_process(home.path());
    sign_in(&file, REFRESHED, 100, "rt1");
    let stuck = file.lock_oauth_refresh(REFRESHED).unwrap();
    let keychain =
        process(home.path(), &keys).with_file_store_save_wait(Duration::from_millis(200));

    let started = Instant::now();
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(put(&keychain, "v", "from-the-keychain-process")));
    let result = finished.recv_timeout(Duration::from_secs(1));
    let elapsed = started.elapsed();
    drop(stuck);

    let err = result
        .expect("the update gives up within its bound")
        .expect_err("nothing is written while the refresh may still save");
    assert!(err.is_busy(), "{err:?}");
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
    assert!(home.path().join(PLAINTEXT_FILE).exists());
    assert!(!home.path().join(ENCRYPTED_FILE).exists());
}

#[test]
fn the_move_run_inside_a_refresh_of_this_process_does_not_wait_on_it() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    sign_in(&file_process(home.path()), REFRESHED, 100, "rt1");
    let keychain = process(home.path(), &keys);
    let own = keychain.lock_oauth_refresh(REFRESHED).unwrap();

    let started = Instant::now();
    assert_eq!(access_token(&keychain.load().unwrap(), REFRESHED), "rt1");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
    save_sign_in(&keychain, REFRESHED, 200, "rt2");
    drop(own);

    let mut plaintext = Credentials::default();
    plaintext
        .oauth
        .insert("b:https://b/".to_owned(), oauth_entry(1, "b"));
    write_plaintext(home.path(), &plaintext);
    let own = keychain.lock_oauth_refresh("b:https://b/").unwrap();
    let started = Instant::now();
    put(&keychain, "v", "x").unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(own);
    let doc = process(home.path(), &keys).load().unwrap();
    assert_eq!(access_token(&doc, REFRESHED), "rt2");
    assert_eq!(access_token(&doc, "b:https://b/"), "b");
}

/// Two keychain processes refresh two entries of `credentials.json` at once. Each holds its
/// refresh lock until its save lands, so a save that waited for the other refresh would hold both
/// until the wait gave up, and both rotated tokens would be lost. A keychain process's save goes
/// into the encrypted store, so its refresh never has to hold the move back.
#[test]
fn a_save_never_waits_for_another_keychain_process_refresh() {
    const OTHER: &str = "github:https://api.githubcopilot.com/mcp/";
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let file = file_process(home.path());
    sign_in(&file, REFRESHED, 100, "rt1");
    sign_in(&file, OTHER, 100, "other-rt1");
    // The other keychain process's refresh of OTHER, whose save waits until this one's lands.
    let other = hold_refresh_elsewhere(home.path(), OTHER);
    let keychain = process(home.path(), &keys);
    let own = keychain.lock_oauth_refresh(REFRESHED).unwrap();
    assert_eq!(access_token(&keychain.load().unwrap(), REFRESHED), "rt1");

    let (saved, landed) = std::sync::mpsc::channel();
    let saver = std::thread::spawn(move || {
        save_sign_in(&keychain, REFRESHED, 200, "rt2");
        drop(own);
        saved.send(()).unwrap();
    });
    let landed = landed.recv_timeout(Duration::from_secs(10)).is_ok();
    drop(other);
    saver.join().unwrap();
    assert!(
        landed,
        "the save waited for another keychain process's refresh"
    );

    let doc = process(home.path(), &keys).load().unwrap();
    assert_eq!(access_token(&doc, REFRESHED), "rt2");
    assert_eq!(access_token(&doc, OTHER), "other-rt1");
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
}

fn remove_sign_in(store: &CredentialStore, key: &str) -> Result<(), SecretsError> {
    store.update(|doc| {
        doc.oauth.remove(key);
        Ok::<_, SecretsError>(())
    })
}

/// A removal in a keychain process holds the entry's refresh lock across its update, and that
/// update moves `credentials.json` in. The move must not wait on the removal's own lock.
#[test]
fn a_removal_of_a_sign_in_still_in_the_plaintext_file_moves_it_without_waiting_on_itself() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    sign_in(&file_process(home.path()), REFRESHED, 100, "rt1");
    let keychain = process(home.path(), &keys);

    let (done, removed) = std::sync::mpsc::channel();
    let remover = std::thread::spawn(move || {
        let held = keychain
            .lock_oauth_refresh_for_removal(REFRESHED, Duration::from_secs(10))
            .unwrap();
        let removed = remove_sign_in(&keychain, REFRESHED);
        drop(held);
        done.send(removed).unwrap();
    });
    let removed = removed.recv_timeout(Duration::from_secs(10));
    remover.join().unwrap();
    removed
        .expect("the removal waited on its own refresh lock")
        .unwrap();

    assert!(!home.path().join(PLAINTEXT_FILE).exists());
    let doc = process(home.path(), &keys).load().unwrap();
    assert!(!doc.oauth.contains_key(REFRESHED));
}

/// A file-store process refreshes an entry while a keychain process removes it: the removal
/// waits for the refresh's save into `credentials.json`, then moves that file in and removes
/// the rotated entry with it.
#[test]
fn a_keychain_removal_waits_for_a_file_process_refresh_and_removes_what_it_saved() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let file = file_process(home.path());
    sign_in(&file, REFRESHED, 100, "rt1");
    let refresh = file.lock_oauth_refresh(REFRESHED).unwrap();

    let remover = {
        let keychain = process(home.path(), &keys);
        std::thread::spawn(move || {
            let held = keychain.lock_oauth_refresh_for_removal(REFRESHED, Duration::from_secs(10));
            let removed = remove_sign_in(&keychain, REFRESHED);
            drop(held);
            removed
        })
    };
    std::thread::sleep(Duration::from_millis(300));
    assert!(!remover.is_finished(), "the removal waits for the refresh");
    save_sign_in(&file, REFRESHED, 200, "rt2");
    drop(refresh);
    remover.join().unwrap().unwrap();

    assert!(!home.path().join(PLAINTEXT_FILE).exists());
    let doc = process(home.path(), &keys).load().unwrap();
    assert!(!doc.oauth.contains_key(REFRESHED), "{:?}", doc.oauth.keys());
}

#[cfg(unix)]
fn plaintext_elsewhere(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("creds.json");
    let mut doc = Credentials::default();
    doc.oauth
        .insert("s:https://s/".to_owned(), oauth_entry(1, SECRET));
    std::fs::write(&path, &*doc.to_json().unwrap()).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn a_symlinked_plaintext_store_moves_and_names_the_copy_it_leaves() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let target = plaintext_elsewhere(outside.path());
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::os::unix::fs::symlink(&target, home.path().join(PLAINTEXT_FILE)).unwrap();

    let (doc, warnings) = warnings_of(|| process(home.path(), &keys).load().unwrap());
    assert_eq!(access_token(&doc, "s:https://s/"), SECRET);
    assert_eq!(
        std::fs::symlink_metadata(home.path().join(PLAINTEXT_FILE))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotFound,
        "the link is gone"
    );
    assert!(
        std::fs::read_to_string(&target).unwrap().contains(SECRET),
        "the file the link pointed at is never deleted"
    );
    assert_eq!(
        std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o644,
        "nor changed: it is outside the agent home"
    );
    let target = dunce::canonicalize(&target).unwrap();
    assert!(
        warnings.contains(&target.display().to_string()),
        "the copy left behind is named: {warnings}"
    );
    assert!(!warnings.contains(SECRET), "{warnings}");
    let other = process(home.path(), &keys);
    let doc = other.load().unwrap();
    assert_eq!(access_token(&doc, "s:https://s/"), SECRET);
    assert_eq!(
        other.take_notices(),
        vec![],
        "only the process that moved it tells"
    );
}

/// The user, not only the log, hears where the plaintext a moved-in link shared stays: once, from
/// the process that moved it.
#[cfg(unix)]
#[test]
fn a_moved_in_linked_plaintext_store_tells_the_user_where_its_copy_stays() {
    use crate::notice::{PlaintextCopy, PlaintextHeld};

    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let target = plaintext_elsewhere(outside.path());
    std::os::unix::fs::symlink(&target, home.path().join(PLAINTEXT_FILE)).unwrap();
    let store = process(home.path(), &keys);

    put(&store, "a", "fresh").unwrap();

    let target = dunce::canonicalize(&target).unwrap();
    let notices = store.take_notices();
    assert_eq!(
        notices,
        vec![StoreNotice::PlaintextCopyLeft {
            held: PlaintextHeld::SignInsAndValues,
            copy: PlaintextCopy::At(target.clone()),
        }]
    );
    assert_eq!(
        notices[0].to_string(),
        format!(
            "A plaintext copy of your MCP sign-ins and secret values remains at {}; delete it.",
            target.display()
        )
    );
    assert_eq!(store.take_notices(), vec![], "reported once");
    assert!(std::fs::read_to_string(&target).unwrap().contains(SECRET));
}

#[cfg(unix)]
#[test]
fn a_hard_linked_plaintext_store_moves_and_warns_of_its_other_name() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let other = plaintext_elsewhere(home.path());
    std::fs::hard_link(&other, home.path().join(PLAINTEXT_FILE)).unwrap();

    let (doc, warnings) = warnings_of(|| process(home.path(), &keys).load().unwrap());
    assert_eq!(access_token(&doc, "s:https://s/"), SECRET);
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
    assert!(std::fs::read_to_string(&other).unwrap().contains(SECRET));
    assert!(
        warnings.contains("other_names=1"),
        "the other name is reported: {warnings}"
    );
    assert!(!warnings.contains(SECRET), "{warnings}");
}

#[cfg(unix)]
#[test]
fn a_moved_in_hard_linked_plaintext_store_tells_the_user_of_its_other_name() {
    use crate::notice::{PlaintextCopy, PlaintextHeld};

    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let other = plaintext_elsewhere(home.path());
    std::fs::hard_link(&other, home.path().join(PLAINTEXT_FILE)).unwrap();
    let store = process(home.path(), &keys);

    store.load().unwrap();

    let removed = canonical_home(home.path()).unwrap().join(PLAINTEXT_FILE);
    let notices = store.take_notices();
    assert_eq!(
        notices,
        vec![StoreNotice::PlaintextCopyLeft {
            held: PlaintextHeld::SignInsAndValues,
            copy: PlaintextCopy::OtherNames {
                of: removed.clone(),
                names: 1,
            },
        }]
    );
    assert_eq!(
        notices[0].to_string(),
        format!(
            "A plaintext copy of your MCP sign-ins and secret values remains under another name \
             (a hard link) of {}; delete it.",
            removed.display()
        )
    );
}

#[test]
fn a_plain_plaintext_store_moves_without_a_warning() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    sign_in(&file_process(home.path()), "s:https://s/", 1, SECRET);
    let store = process(home.path(), &keys);
    let (doc, warnings) = warnings_of(|| store.load().unwrap());
    assert_eq!(access_token(&doc, "s:https://s/"), SECRET);
    assert_eq!(warnings, "");
    assert_eq!(store.take_notices(), vec![], "no copy stays");
}

/// Each sealed write syncs the directory its file was renamed into before the update returns:
/// at that point the file on disk already holds the new write.
#[cfg(unix)]
#[test]
fn a_sealed_write_syncs_its_directory_before_the_update_returns() {
    use std::sync::Mutex;
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let store = process(home.path(), &keys);
    let synced = Arc::new(Mutex::new(Vec::new()));
    let seen = synced.clone();
    let file = home.path().join(ENCRYPTED_FILE);

    crate::backend::with_dir_sync_hook(
        move |dir, result| {
            let generation = Envelope::parse(&std::fs::read(&file).unwrap())
                .unwrap()
                .generation;
            seen.lock()
                .unwrap()
                .push((dir.to_path_buf(), generation, result.is_ok()));
            result
        },
        || {
            put(&store, "a", SECRET).unwrap();
            put(&store, "b", SECRET).unwrap();
        },
    );

    let home = canonical_home(home.path()).unwrap();
    assert_eq!(
        *synced.lock().unwrap(),
        vec![(home.clone(), 1, true), (home, 2, true)]
    );
}
