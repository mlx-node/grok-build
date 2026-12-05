use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use zeroize::Zeroizing;

use crate::backend::{FileBackend, KeychainBackend};
use crate::enc::Envelope;
use crate::error::SecretsError;
use crate::key::KeyFetcher;
use crate::model::{OAuthEntry, StoredValue};
use crate::os::fake::FakeKeyStore;
use crate::os::{DataKey, KeyDelete, key_account};
use crate::select::{Selection, SelectionReason, StoreKind, UnavailableReason, canonical_home};
use crate::store::{CredentialStore, KeyReset, Rekeyed};
use crate::{ENCRYPTED_FILE, PLAINTEXT_FILE};

const SECRET: &str = "ghp_reset_rekey_SECRET_0123";

fn fetcher(home: &Path, keys: &Arc<FakeKeyStore>) -> Arc<KeyFetcher> {
    KeyFetcher::new(keys.clone(), key_account(home), Duration::from_secs(5))
}

/// One keychain process of `home` over the shared fake key store.
fn keychain_process(home: &Path, keys: &Arc<FakeKeyStore>) -> CredentialStore {
    let home = canonical_home(home).unwrap();
    let key = fetcher(&home, keys);
    CredentialStore::with_backend_and_key(
        &home,
        Selection {
            kind: StoreKind::Keychain,
            reason: SelectionReason::Default,
        },
        Box::new(KeychainBackend::new(&home, key.clone())),
        Ok(key),
    )
}

/// A process told to use the file store (`[credentials] store = "file"`), which can still reach
/// the key item when `keys` is given.
fn file_process(home: &Path, keys: Option<&Arc<FakeKeyStore>>) -> CredentialStore {
    let home = canonical_home(home).unwrap();
    CredentialStore::with_backend_and_key(
        &home,
        Selection {
            kind: StoreKind::File,
            reason: SelectionReason::Setting,
        },
        Box::new(FileBackend::new(&home, true)),
        keys.map(|keys| fetcher(&home, keys))
            .ok_or(UnavailableReason::NotBuilt),
    )
}

fn put(store: &CredentialStore, id: &str, text: &str) -> Result<(), SecretsError> {
    store.update(|doc| {
        doc.values.insert(
            id.to_owned(),
            StoredValue {
                value: Zeroizing::new(text.to_owned()),
                origin: "user".to_owned(),
                server: "github".to_owned(),
                dest: "url:https://api.github.com:443".to_owned(),
                created_at: 1,
            },
        );
        Ok::<_, SecretsError>(())
    })
}

fn account(home: &Path) -> String {
    key_account(&canonical_home(home).unwrap())
}

fn envelope(home: &Path) -> Envelope {
    Envelope::parse(&std::fs::read(home.join(ENCRYPTED_FILE)).unwrap()).unwrap()
}

#[test]
fn reset_deletes_the_encrypted_store_its_orphans_and_the_key_item_and_keeps_the_file_store() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let store = keychain_process(home.path(), &keys);
    put(&store, "a", SECRET).unwrap();
    let orphan = home
        .path()
        .join(format!("{ENCRYPTED_FILE}.orphan-1700000000"));
    let orphan_2 = home
        .path()
        .join(format!("{ENCRYPTED_FILE}.orphan-1700000000-1"));
    std::fs::write(&orphan, "old").unwrap();
    std::fs::write(&orphan_2, "older").unwrap();
    let plaintext = home.path().join(PLAINTEXT_FILE);
    let unrelated = home.path().join("credentials.encrypted-notes");
    std::fs::write(&unrelated, "keep").unwrap();

    let report = store.reset().unwrap();

    assert_eq!(report.removed.len(), 3, "{:?}", report.removed);
    assert!(matches!(report.key, KeyReset::Deleted), "{:?}", report.key);
    assert_eq!(report.key_account, account(home.path()));
    assert_eq!(report.kept, None, "a keychain process keeps no file store");
    assert!(!home.path().join(ENCRYPTED_FILE).exists());
    assert!(!orphan.exists() && !orphan_2.exists());
    assert!(unrelated.exists(), "only the store's own files go");
    assert!(!plaintext.exists());
    assert!(keys.key(&account(home.path())).is_none());
    assert!(
        store.load().unwrap().is_empty(),
        "no cached document survives"
    );

    put(&store, "b", "after-the-reset").unwrap();
    assert_eq!(keys.adds(), 2, "the next write makes a new key item");
    let doc = keychain_process(home.path(), &keys).load().unwrap();
    assert_eq!(doc.values["b"].value.as_str(), "after-the-reset");
    assert!(!doc.values.contains_key("a"));
}

#[test]
fn reset_of_a_file_store_with_no_encrypted_store_deletes_nothing_and_keeps_credentials_json() {
    let delete_answers = [None, Some(KeyDelete::NoSession), Some(KeyDelete::Locked)];
    for answer in delete_answers {
        let home = tempfile::tempdir().unwrap();
        let keys = FakeKeyStore::new();
        keys.answer_deletes(answer.clone());
        let file = file_process(home.path(), Some(&keys));
        put(&file, "a", SECRET).unwrap();
        let plaintext = canonical_home(home.path()).unwrap().join(PLAINTEXT_FILE);
        let before = std::fs::read(&plaintext).unwrap();

        let report = file.reset().unwrap();

        assert!(
            report.removed.is_empty(),
            "{answer:?}: {:?}",
            report.removed
        );
        match answer {
            None => assert!(matches!(report.key, KeyReset::NotFound), "{:?}", report.key),
            Some(KeyDelete::NoSession) => assert!(
                matches!(report.key, KeyReset::Failed(SecretsError::NoSession)),
                "{:?}",
                report.key
            ),
            _ => assert!(
                matches!(report.key, KeyReset::Failed(SecretsError::Locked)),
                "{:?}",
                report.key
            ),
        }
        assert_eq!(report.kept.as_deref(), Some(plaintext.as_path()));
        assert_eq!(std::fs::read(&plaintext).unwrap(), before);
        assert_eq!(file.load().unwrap().values["a"].value.as_str(), SECRET);
    }
}

#[test]
fn reset_of_an_empty_home_finds_nothing() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let report = file_process(home.path(), Some(&keys)).reset().unwrap();
    assert!(report.removed.is_empty(), "{:?}", report.removed);
    assert!(matches!(report.key, KeyReset::NotFound), "{:?}", report.key);
    assert_eq!(report.kept, None);
    assert!(
        std::fs::read_dir(home.path())
            .unwrap()
            .all(|entry| { entry.unwrap().file_name() == crate::LOCK_FILE })
    );
}

#[test]
fn reset_lets_an_explicit_file_store_write_again_beside_a_deleted_encrypted_store() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    put(&keychain_process(home.path(), &keys), "a", SECRET).unwrap();
    let file = file_process(home.path(), Some(&keys));

    let err = put(&file, "b", "plain").unwrap_err();
    assert_eq!(err.status(), "credentials_store_changed");
    let message = err.to_string();
    assert!(
        message.contains("mlx agent mcp secrets reset"),
        "an explicit file store names the way out: {message}"
    );
    assert!(!message.contains("restart"), "{message}");

    let report = file.reset().unwrap();
    assert_eq!(report.removed.len(), 1);
    assert!(matches!(report.key, KeyReset::Deleted), "{:?}", report.key);
    assert!(keys.key(&account(home.path())).is_none());

    put(&file, "b", "plain").unwrap();
    let text = std::fs::read_to_string(home.path().join(PLAINTEXT_FILE)).unwrap();
    assert!(text.contains("plain"), "{text}");
}

#[test]
fn a_file_store_picked_by_auto_still_asks_for_a_restart() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join(ENCRYPTED_FILE), "{}").unwrap();
    let home = canonical_home(home.path()).unwrap();
    let file = CredentialStore::with_backend(
        &home,
        Selection {
            kind: StoreKind::File,
            reason: SelectionReason::KeychainUnreachable,
        },
        Box::new(FileBackend::new(&home, false)),
    );
    let message = put(&file, "a", "x").unwrap_err().to_string();
    assert!(message.contains("restart the agent"), "{message}");
    assert!(!message.contains("secrets reset"), "{message}");
}

#[test]
fn reset_with_a_locked_keychain_still_deletes_the_files_and_reports_the_kept_item() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let store = keychain_process(home.path(), &keys);
    put(&store, "a", SECRET).unwrap();
    keys.answer_deletes(Some(KeyDelete::Locked));

    let report = store.reset().unwrap();

    assert!(!home.path().join(ENCRYPTED_FILE).exists());
    assert!(
        matches!(&report.key, KeyReset::Failed(e) if e.status() == "credentials_locked"),
        "{:?}",
        report.key
    );
    assert!(keys.key(&account(home.path())).is_some(), "the item stays");
}

#[test]
fn reset_in_a_process_without_the_keychain_deletes_the_files_and_says_so() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    put(&keychain_process(home.path(), &keys), "a", SECRET).unwrap();

    let report = file_process(home.path(), None).reset().unwrap();

    assert_eq!(report.removed.len(), 1);
    assert!(
        matches!(
            report.key,
            KeyReset::Unavailable(UnavailableReason::NotBuilt)
        ),
        "{:?}",
        report.key
    );
    assert!(keys.key(&account(home.path())).is_some());
}

/// A refresh in another process holds its refresh lock and has loaded its entry when the reset
/// runs. The reset does not wait for it; the refresh's save (which only replaces an entry that is
/// still stored, as the MCP adapter's refresh save does) then finds no store and writes nothing:
/// no new `credentials.enc`, no new key item.
#[test]
fn a_refresh_that_saves_after_a_reset_leaves_no_store_and_no_key_item() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let refreshing = keychain_process(home.path(), &keys);
    let key = "gh:http://localhost/mcp";
    let entry =
        |token: &str| OAuthEntry::from_value(&serde_json::json!({ "refresh_token": token }));
    refreshing
        .update(|doc| {
            doc.oauth.insert(key.to_owned(), entry("rt-0").unwrap());
            Ok::<_, SecretsError>(())
        })
        .unwrap();
    let refresh = refreshing.lock_oauth_refresh(key).unwrap();
    assert!(refreshing.load().unwrap().oauth.contains_key(key));

    keychain_process(home.path(), &keys).reset().unwrap();
    refreshing
        .update(|doc| {
            if let Some(stored) = doc.oauth.get_mut(key) {
                *stored = entry("rt-1").unwrap();
            }
            Ok::<_, SecretsError>(())
        })
        .unwrap();
    drop(refresh);

    assert!(!home.path().join(ENCRYPTED_FILE).exists());
    assert!(keys.key(&account(home.path())).is_none());
    assert_eq!(keys.adds(), 1, "no new key item");
    assert!(refreshing.load().unwrap().is_empty());
}

#[test]
fn reset_of_an_empty_home_removes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let report = keychain_process(home.path(), &keys).reset().unwrap();
    assert!(report.removed.is_empty());
    assert!(matches!(report.key, KeyReset::NotFound), "{:?}", report.key);
}

/// Copy `from`'s encrypted store into `to`, as a moved or renamed agent home has it.
fn move_store(from: &Path, to: &Path) {
    std::fs::copy(from.join(ENCRYPTED_FILE), to.join(ENCRYPTED_FILE)).unwrap();
}

#[test]
fn rekey_seals_a_moved_store_with_this_homes_key_and_keeps_every_value() {
    let old_home = tempfile::tempdir().unwrap();
    let new_home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    put(&keychain_process(old_home.path(), &keys), "a", SECRET).unwrap();
    let old_generation = envelope(old_home.path()).generation;
    move_store(old_home.path(), new_home.path());

    let store = keychain_process(new_home.path(), &keys);
    let err = store.load().unwrap_err();
    assert_eq!(err.status(), "credentials_moved");
    assert!(err.to_string().contains("secrets rekey"), "{err}");

    assert_eq!(store.rekey().unwrap(), Rekeyed::Rekeyed);

    let sealed = envelope(new_home.path());
    assert_eq!(sealed.account, account(new_home.path()));
    assert_eq!(sealed.generation, old_generation + 1);
    assert!(
        keys.key(&account(new_home.path())).is_some(),
        "the new home got its own item"
    );
    assert!(
        keys.key(&account(old_home.path())).is_some(),
        "the old home's item stays: a copy may still use it"
    );
    let text = std::fs::read_to_string(new_home.path().join(ENCRYPTED_FILE)).unwrap();
    assert!(!text.contains(SECRET), "{text}");
    for reader in [store.clone(), keychain_process(new_home.path(), &keys)] {
        assert_eq!(reader.load().unwrap().values["a"].value.as_str(), SECRET);
    }
    let doc = keychain_process(old_home.path(), &keys).load().unwrap();
    assert_eq!(
        doc.values["a"].value.as_str(),
        SECRET,
        "the old copy still opens"
    );

    assert_eq!(store.rekey().unwrap(), Rekeyed::AlreadyCurrent);
    assert_eq!(envelope(new_home.path()).generation, old_generation + 1);
}

/// `GROK_HOME` pointed at a test home while held; tests that set it run one at a time. The live
/// store's home is `GROK_HOME`, so link tests run with their home as it.
#[cfg(unix)]
struct LiveHome {
    previous: Option<std::ffi::OsString>,
    _serial: parking_lot::MutexGuard<'static, ()>,
}

#[cfg(unix)]
impl LiveHome {
    fn set(home: &Path) -> LiveHome {
        static SERIAL: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
        let serial = SERIAL.lock();
        let previous = std::env::var_os("GROK_HOME");
        // SAFETY: the tests that change GROK_HOME hold SERIAL; every other reader goes through
        // std's own environment lock.
        unsafe { std::env::set_var("GROK_HOME", canonical_home(home).unwrap()) };
        LiveHome {
            previous,
            _serial: serial,
        }
    }
}

#[cfg(unix)]
impl Drop for LiveHome {
    fn drop(&mut self) {
        // SAFETY: as in `LiveHome::set`.
        unsafe {
            match self.previous.take() {
                Some(previous) => std::env::set_var("GROK_HOME", previous),
                None => std::env::remove_var("GROK_HOME"),
            }
        }
    }
}

/// `credentials.enc` here is a link to another home's store, which names that home's key item
/// (so this home reports `credentials_moved`). Rekey gives this home its own file in place of the
/// link and leaves the other home's store byte for byte as it was.
#[cfg(unix)]
#[test]
fn rekey_through_a_link_to_another_homes_store_leaves_that_store_as_it_is() {
    use crate::test_logs::warnings_of;

    let other = tempfile::tempdir().unwrap();
    let here = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    put(&keychain_process(other.path(), &keys), "a", SECRET).unwrap();
    let other_file = canonical_home(other.path()).unwrap().join(ENCRYPTED_FILE);
    let before = std::fs::read(&other_file).unwrap();
    let link = here.path().join(ENCRYPTED_FILE);
    std::os::unix::fs::symlink(&other_file, &link).unwrap();

    let (rekeyed, warnings) = {
        let _live = LiveHome::set(here.path());
        warnings_of(|| keychain_process(here.path(), &keys).rekey())
    };

    assert_eq!(rekeyed.unwrap(), Rekeyed::Rekeyed);
    assert!(
        std::fs::read(&other_file).unwrap() == before,
        "the other home's store is untouched"
    );
    assert!(
        !std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(envelope(here.path()).account, account(here.path()));
    assert!(
        warnings.contains(&other_file.display().to_string()),
        "the warning names the file left alone: {warnings}"
    );
    for home in [other.path(), here.path()] {
        assert_eq!(
            keychain_process(home, &keys).load().unwrap().values["a"]
                .value
                .as_str(),
            SECRET
        );
    }
}

/// A link under the live agent home to this home's own store (a dotfile-managed home) is
/// written through: the link stays and its target gets the write.
#[cfg(unix)]
#[test]
fn a_write_follows_a_link_to_this_homes_own_store() {
    let here = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    let _live = LiveHome::set(here.path());
    let store = keychain_process(here.path(), &keys);
    put(&store, "a", SECRET).unwrap();
    let managed = canonical_home(here.path()).unwrap().join("managed");
    std::fs::create_dir(&managed).unwrap();
    let target = managed.join(ENCRYPTED_FILE);
    let link = here.path().join(ENCRYPTED_FILE);
    std::fs::rename(&link, &target).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let synced = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let seen = synced.clone();
    crate::backend::with_dir_sync_hook(
        move |dir, result| {
            seen.lock().push(dir.to_path_buf());
            result
        },
        || put(&store, "b", "second").unwrap(),
    );

    assert_eq!(
        *synced.lock(),
        vec![managed.clone()],
        "the directory the rename landed in"
    );
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let doc = keychain_process(here.path(), &keys).load().unwrap();
    assert_eq!(doc.values["b"].value.as_str(), "second");
    assert_eq!(envelope(&managed).generation, 2);
}

#[cfg(unix)]
fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .unwrap()
        .file_type()
        .is_symlink()
}

/// `credentials.json` here is a link to another home's file store. A write under this home's lock
/// gives this home its own file in place of the link, keeps what the link showed, and leaves the
/// other home's store byte for byte as it was.
#[cfg(unix)]
#[test]
fn a_file_store_write_never_goes_through_a_link_to_another_homes_store() {
    use std::os::unix::fs::PermissionsExt as _;

    use crate::test_logs::warnings_of;

    let other = tempfile::tempdir().unwrap();
    let here = tempfile::tempdir().unwrap();
    put(&file_process(other.path(), None), "a", SECRET).unwrap();
    let other_file = canonical_home(other.path()).unwrap().join(PLAINTEXT_FILE);
    let before = std::fs::read(&other_file).unwrap();
    let link = here.path().join(PLAINTEXT_FILE);
    std::os::unix::fs::symlink(&other_file, &link).unwrap();

    let (written, warnings) = {
        let _live = LiveHome::set(here.path());
        warnings_of(|| put(&file_process(here.path(), None), "b", "second"))
    };

    written.unwrap();
    assert!(
        std::fs::read(&other_file).unwrap() == before,
        "the other home's store is untouched"
    );
    assert!(!is_link(&link));
    let mode = std::fs::metadata(&link).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let doc = file_process(here.path(), None).load().unwrap();
    assert_eq!(doc.values["a"].value.as_str(), SECRET);
    assert_eq!(doc.values["b"].value.as_str(), "second");
    assert!(
        warnings.contains(&other_file.display().to_string()),
        "the warning names the file left alone: {warnings}"
    );
    assert!(!warnings.contains(SECRET), "{warnings}");
}

/// `credentials.enc` here is a link to a file outside the agent home. A write replaces the link
/// with this home's own file and leaves the file outside as it was.
#[cfg(unix)]
#[test]
fn a_keychain_store_write_never_goes_through_a_link_out_of_this_home() {
    use crate::test_logs::warnings_of;

    let here = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    put(&keychain_process(here.path(), &keys), "a", SECRET).unwrap();
    let outside_file = canonical_home(outside.path()).unwrap().join(ENCRYPTED_FILE);
    let link = here.path().join(ENCRYPTED_FILE);
    std::fs::rename(&link, &outside_file).unwrap();
    std::os::unix::fs::symlink(&outside_file, &link).unwrap();
    let before = std::fs::read(&outside_file).unwrap();

    let (written, warnings) = {
        let _live = LiveHome::set(here.path());
        warnings_of(|| put(&keychain_process(here.path(), &keys), "b", "second"))
    };

    written.unwrap();
    assert!(
        std::fs::read(&outside_file).unwrap() == before,
        "the file outside the home is untouched"
    );
    assert!(!is_link(&link));
    let doc = keychain_process(here.path(), &keys).load().unwrap();
    assert_eq!(doc.values["a"].value.as_str(), SECRET);
    assert_eq!(doc.values["b"].value.as_str(), "second");
    assert!(
        warnings.contains(&outside_file.display().to_string()),
        "the warning names the file left alone: {warnings}"
    );
}

/// A file-store link to a file inside this home is written through: the link stays.
#[cfg(unix)]
#[test]
fn a_file_store_write_follows_a_link_to_a_file_in_this_home() {
    let here = tempfile::tempdir().unwrap();
    let _live = LiveHome::set(here.path());
    let store = file_process(here.path(), None);
    put(&store, "a", SECRET).unwrap();
    let managed = canonical_home(here.path()).unwrap().join("managed");
    std::fs::create_dir(&managed).unwrap();
    let target = managed.join(PLAINTEXT_FILE);
    let link = here.path().join(PLAINTEXT_FILE);
    std::fs::rename(&link, &target).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();

    put(&store, "b", "second").unwrap();

    assert!(is_link(&link));
    let doc = crate::model::Credentials::from_json(&std::fs::read(&target).unwrap()).unwrap();
    assert_eq!(doc.values["b"].value.as_str(), "second");
}

#[test]
fn rekey_uses_a_key_item_this_home_already_has() {
    let old_home = tempfile::tempdir().unwrap();
    let new_home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    put(&keychain_process(old_home.path(), &keys), "a", SECRET).unwrap();
    move_store(old_home.path(), new_home.path());
    let existing = DataKey::new([7; 32]);
    keys.insert(&account(new_home.path()), existing.clone());
    let adds = keys.adds();

    assert_eq!(
        keychain_process(new_home.path(), &keys).rekey().unwrap(),
        Rekeyed::Rekeyed
    );

    assert_eq!(keys.adds(), adds, "no second item");
    let kept = keys.key(&account(new_home.path())).unwrap();
    assert_eq!(kept.as_bytes(), existing.as_bytes());
    let doc = keychain_process(new_home.path(), &keys).load().unwrap();
    assert_eq!(doc.values["a"].value.as_str(), SECRET);
}

#[test]
fn rekey_without_the_old_homes_key_fails_and_leaves_the_file() {
    let old_home = tempfile::tempdir().unwrap();
    let new_home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    put(&keychain_process(old_home.path(), &keys), "a", SECRET).unwrap();
    move_store(old_home.path(), new_home.path());
    keys.remove(&account(old_home.path()));
    let before = std::fs::read(new_home.path().join(ENCRYPTED_FILE)).unwrap();

    let err = keychain_process(new_home.path(), &keys)
        .rekey()
        .unwrap_err();

    assert!(
        matches!(err, SecretsError::MovedKeyMissing { .. }),
        "{err:?}"
    );
    assert_eq!(err.status(), "credentials_moved");
    assert!(err.to_string().contains("secrets reset"), "{err}");
    assert_eq!(
        std::fs::read(new_home.path().join(ENCRYPTED_FILE)).unwrap(),
        before
    );
    assert!(
        keys.key(&account(new_home.path())).is_none(),
        "nothing made"
    );
}

#[test]
fn rekey_never_reads_an_item_the_file_names_outside_this_programs_accounts() {
    let old_home = tempfile::tempdir().unwrap();
    let new_home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    put(&keychain_process(old_home.path(), &keys), "a", SECRET).unwrap();
    let text = std::fs::read_to_string(old_home.path().join(ENCRYPTED_FILE)).unwrap();
    let forged = text.replace(&account(old_home.path()), "some-other-app-item");
    std::fs::write(new_home.path().join(ENCRYPTED_FILE), forged).unwrap();
    let reads = keys.reads();

    let err = keychain_process(new_home.path(), &keys)
        .rekey()
        .unwrap_err();

    assert!(matches!(err, SecretsError::Corrupt { .. }), "{err:?}");
    assert_eq!(keys.reads(), reads, "no key item was read");
}

#[test]
fn rekey_in_a_file_store_process_beside_an_encrypted_store_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let keys = FakeKeyStore::new();
    put(&keychain_process(home.path(), &keys), "a", SECRET).unwrap();

    let err = file_process(home.path(), Some(&keys)).rekey().unwrap_err();
    assert_eq!(err.status(), "credentials_store_changed");

    let empty = tempfile::tempdir().unwrap();
    assert_eq!(
        file_process(empty.path(), None).rekey().unwrap(),
        Rekeyed::NoStore
    );
}
