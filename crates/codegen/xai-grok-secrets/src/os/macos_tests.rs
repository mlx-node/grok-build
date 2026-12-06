//! The real backend against a throwaway keychain file. Never the login keychain: every read and
//! add is scoped to the file this test creates, and the file is deleted afterwards.
//!
//! Run explicitly: `cargo test -p xai-grok-secrets --features os-keychain -- --ignored`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::{SecureRandom, SystemRandom};
use zeroize::Zeroizing;

use super::MacKeyStore;
use crate::backend::KeychainBackend;
use crate::error::SecretsError;
use crate::key::{KEY_WAIT, KeyFetcher};
use crate::model::StoredValue;
use crate::os::{DataKey, KeyAdd, KeyDelete, KeyRead, OsKeyStore, key_account};
use crate::select::{Selection, SelectionReason, StoreKind, canonical_home};
use crate::store::CredentialStore;

/// Deletes the keychain file (and its search-list entry, if `security` added one) on drop.
struct ThrowawayKeychain {
    path: PathBuf,
}

impl ThrowawayKeychain {
    fn create(dir: &Path) -> Self {
        let path = dir.join("t.keychain-db");
        let mut random = [0u8; 24];
        SystemRandom::new().fill(&mut random).unwrap();
        let password = URL_SAFE_NO_PAD.encode(random);
        security(&["create-keychain", "-p", &password, path_str(&path)]);
        let keychain = Self { path };
        // No auto-lock while the test runs.
        security(&["set-keychain-settings", path_str(&keychain.path)]);
        security(&["unlock-keychain", "-p", &password, path_str(&keychain.path)]);
        keychain
    }
}

impl Drop for ThrowawayKeychain {
    fn drop(&mut self) {
        let _ = Command::new("security")
            .args(["delete-keychain", path_str(&self.path)])
            .output();
    }
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("temp paths are UTF-8")
}

fn security(args: &[&str]) {
    let output = Command::new("security").args(args).output().unwrap();
    assert!(
        output.status.success(),
        "security {}: {}",
        args.first().unwrap_or(&""),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn backend(home: &Path, keys: Arc<MacKeyStore>) -> CredentialStore {
    let key = KeyFetcher::new(keys, key_account(home), KEY_WAIT);
    CredentialStore::with_backend(
        home,
        Selection {
            kind: StoreKind::Keychain,
            reason: SelectionReason::Default,
        },
        Box::new(KeychainBackend::new(home, key)),
    )
}

#[test]
#[ignore = "creates and deletes a throwaway keychain file; run with --ignored"]
fn the_keychain_backend_round_trips_through_a_throwaway_keychain_file() {
    let dir = tempfile::tempdir().unwrap();
    let keychain = ThrowawayKeychain::create(dir.path());
    let keys = Arc::new(MacKeyStore::in_keychain_file(&keychain.path).unwrap());
    let home = canonical_home(&dir.path().join("home")).unwrap();
    let account = key_account(&home);

    assert!(matches!(keys.read(&account), KeyRead::NotFound));

    let store = backend(&home, keys.clone());
    store
        .update(|doc| {
            doc.values.insert(
                "mcp.github.env.GITHUB_TOKEN.3f9a1c07".to_owned(),
                StoredValue {
                    value: Zeroizing::new("ghp_throwaway".to_owned()),
                    origin: "user".to_owned(),
                    server: "github".to_owned(),
                    dest: "cmd:abcd".to_owned(),
                    created_at: 1,
                },
            );
            Ok::<_, SecretsError>(())
        })
        .unwrap();

    let KeyRead::Found(stored) = keys.read(&account) else {
        panic!("the key item is in the throwaway keychain");
    };
    assert!(matches!(
        keys.add(&account, &DataKey::new([0; 32])),
        KeyAdd::Duplicate
    ));
    let KeyRead::Found(after) = keys.read(&account) else {
        panic!("the key item is still there");
    };
    assert_eq!(after.as_bytes(), stored.as_bytes(), "add never overwrites");

    let fresh = backend(&home, keys.clone());
    let doc = fresh.load().unwrap();
    assert_eq!(
        doc.values["mcp.github.env.GITHUB_TOKEN.3f9a1c07"]
            .value
            .as_str(),
        "ghp_throwaway"
    );

    security(&[
        "find-generic-password",
        "-s",
        "mlx-agent",
        "-a",
        &account,
        path_str(&keychain.path),
    ]);
    assert!(matches!(
        keys.read("credentials-key:v1:00000000000000000000000000000000"),
        KeyRead::NotFound
    ));

    assert!(matches!(keys.delete(&account), KeyDelete::Deleted));
    assert!(matches!(keys.read(&account), KeyRead::NotFound));
    assert!(matches!(keys.delete(&account), KeyDelete::NotFound));
}
