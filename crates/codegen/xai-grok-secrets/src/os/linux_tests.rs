//! The prompt wait, and the real backend against a throwaway GNOME Keyring on a private bus.
//!
//! The `#[ignore]` tests never touch the login keyring of the user who runs them: each starts its
//! own `dbus-daemon` (no service directory, so nothing is activated and no prompt can show) and
//! its own `gnome-keyring-daemon` with every XDG directory inside a temp dir, and kills both on
//! drop. They need `dbus-daemon` and `gnome-keyring-daemon` on `PATH`. Run explicitly:
//! `cargo test -p xai-grok-secrets --features os-keychain -- --ignored os::linux`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::stream;
use zeroize::Zeroizing;

use super::*;
use crate::backend::KeychainBackend;
use crate::error::SecretsError;
use crate::key::KeyFetcher;
use crate::model::StoredValue;
use crate::os::key_account;
use crate::select::{Selection, SelectionReason, StoreKind, canonical_home};
use crate::store::CredentialStore;

#[test]
fn a_completed_prompt_goes_on_and_a_dismissed_one_is_denied() {
    let end = |answer: Result<bool, String>| {
        async_io::block_on(prompt_end(stream::iter([answer]), Duration::from_secs(5)))
    };
    assert!(matches!(end(Ok(false)), PromptEnd::Completed));
    assert!(matches!(end(Ok(true)), PromptEnd::Dismissed));
    assert!(matches!(
        end(Err("bad arguments".to_owned())),
        PromptEnd::Broken(detail) if detail == "bad arguments"
    ));
}

#[test]
fn an_unanswered_prompt_ends_when_the_wait_does() {
    let started = Instant::now();
    let end = async_io::block_on(prompt_end(
        stream::pending::<Result<bool, String>>(),
        Duration::from_millis(50),
    ));
    assert!(matches!(end, PromptEnd::Unanswered), "{end:?}");
    assert!(started.elapsed() < Duration::from_millis(500));
}

#[test]
fn a_prompt_whose_signal_stream_ends_is_broken() {
    let end = async_io::block_on(prompt_end(
        stream::empty::<Result<bool, String>>(),
        Duration::from_secs(5),
    ));
    assert!(matches!(end, PromptEnd::Broken(_)), "{end:?}");
}

const PASSWORD: &str = "throwaway-login-password";
const SECRETS_NAME: &str = "org.freedesktop.secrets";

#[expect(
    clippy::disallowed_methods,
    reason = "a test daemon, killed and waited for by PrivateBus::drop"
)]
fn spawn(command: &mut Command) -> Child {
    command.spawn().expect("start a test daemon")
}

/// Every variable a daemon gets: nothing of the caller's session leaks in.
fn isolated(program: &str) -> Command {
    let mut command = Command::new(program);
    command.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
}

/// A `dbus-daemon` on a socket in a temp dir, with an optional GNOME Keyring on it.
struct PrivateBus {
    dir: tempfile::TempDir,
    address: String,
    bus: Child,
    keyring: Option<Child>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Login {
    /// `--unlock`: the login keyring is created (or opened) with [`PASSWORD`] and unlocked.
    Unlocked,
    /// No password: no login keyring is created.
    Absent,
}

impl PrivateBus {
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("bus.conf");
        std::fs::write(
            &config,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
                dir.path().join("bus").display()
            ),
        )
        .unwrap();
        let mut bus = spawn(
            isolated("dbus-daemon")
                .arg("--nofork")
                .arg(format!("--config-file={}", config.display()))
                .arg("--print-address=1")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null()),
        );
        let address = first_line(bus.stdout.as_mut().unwrap());
        assert!(
            address.starts_with("unix:"),
            "dbus-daemon printed {address:?}"
        );
        Self {
            dir,
            address,
            bus,
            keyring: None,
        }
    }

    fn with_keyring(login: Login) -> Self {
        let mut bus = Self::start();
        bus.start_keyring(login);
        bus
    }

    fn start_keyring(&mut self, login: Login) {
        let root = self.dir.path();
        let runtime = root.join("run");
        let data = root.join("data");
        let home = root.join("home");
        for dir in [&runtime, &data, &home] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut command = isolated("gnome-keyring-daemon");
        command
            .args(["--foreground", "--components=secrets"])
            .env("DBUS_SESSION_BUS_ADDRESS", &self.address)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_DATA_HOME", &data)
            .env("HOME", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if login == Login::Unlocked {
            command.arg("--unlock");
        }
        let mut keyring = spawn(&mut command);
        let mut stdin = keyring.stdin.take().unwrap();
        if login == Login::Unlocked {
            stdin.write_all(PASSWORD.as_bytes()).unwrap();
        }
        drop(stdin);
        // The daemon points its stdout at /dev/null once it has started: EOF means ready.
        let mut printed = String::new();
        keyring
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut printed)
            .unwrap();
        self.keyring = Some(keyring);
        self.wait_for_secret_service();
    }

    fn wait_for_secret_service(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        async_io::block_on(async {
            let connection = zbus::connection::Builder::address(self.address.as_str())
                .unwrap()
                .build()
                .await
                .unwrap();
            let dbus = zbus::fdo::DBusProxy::new(&connection).await.unwrap();
            while !dbus
                .name_has_owner(SECRETS_NAME.try_into().unwrap())
                .await
                .unwrap()
            {
                assert!(Instant::now() < deadline, "no Secret Service on the bus");
                async_io::Timer::after(Duration::from_millis(50)).await;
            }
        });
    }

    fn store(&self) -> Arc<SecretServiceKeyStore> {
        Arc::new(SecretServiceKeyStore::on_bus(
            &self.address,
            Duration::from_secs(5),
        ))
    }

    fn connect(&self) -> Connection {
        async_io::block_on(
            zbus::connection::Builder::address(self.address.as_str())
                .unwrap()
                .build(),
        )
        .unwrap()
    }

    /// Key items of this program in any keyring, found the way another program would search.
    fn items(&self) -> usize {
        let connection = self.connect();
        async_io::block_on(async {
            let service = service(&connection).await.unwrap();
            let (unlocked, locked) = service
                .search_items(HashMap::from([("service", KEY_SERVICE)]))
                .await
                .unwrap();
            unlocked.len() + locked.len()
        })
    }

    /// A second item for `account`, the way another program could add one: `replace = false`.
    fn add_raw_item(&self, account: &str, key: &[u8; 32]) {
        let connection = self.connect();
        async_io::block_on(async {
            let service = service(&connection).await.unwrap();
            let (_, session) = service
                .open_session("plain", &Value::from(""))
                .await
                .unwrap();
            let keyring = default_collection(&connection, &service, Duration::from_secs(5))
                .await
                .unwrap();
            let secret = SecretIn {
                session: ObjectPath::from(&session),
                parameters: &[],
                value: key,
                content_type: CONTENT_TYPE,
            };
            let (_, prompt) = collection(&connection, &keyring)
                .await
                .unwrap()
                .create_item(properties(account), &secret, false)
                .await
                .unwrap();
            assert_eq!(prompt.as_str(), NONE);
        });
    }

    fn lock_login(&self) {
        let connection = self.connect();
        async_io::block_on(async {
            let service = service(&connection).await.unwrap();
            let login = service.read_alias("default").await.unwrap();
            let (locked, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) =
                service.inner().call("Lock", &(vec![login],)).await.unwrap();
            assert_eq!(locked.len(), 1);
            assert_eq!(prompt.as_str(), NONE);
        });
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        for child in self
            .keyring
            .iter_mut()
            .chain(std::iter::once(&mut self.bus))
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn first_line(out: &mut impl Read) -> String {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while out.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' {
        line.push(byte[0]);
    }
    String::from_utf8(line).unwrap()
}

fn backend(home: &Path, keys: Arc<SecretServiceKeyStore>) -> CredentialStore {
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

fn found(read: KeyRead) -> DataKey {
    match read {
        KeyRead::Found(key) => key,
        other => panic!("expected the key item, got {other:?}"),
    }
}

const OTHER_ACCOUNT: &str = "credentials-key:v1:00000000000000000000000000000000";

#[test]
#[ignore = "starts a private dbus-daemon and gnome-keyring-daemon; run with --ignored"]
fn the_secret_service_backend_round_trips_through_a_throwaway_keyring() {
    let bus = PrivateBus::with_keyring(Login::Unlocked);
    let keys = bus.store();
    let dir = tempfile::tempdir().unwrap();
    let home = canonical_home(&dir.path().join("home")).unwrap();
    let account = key_account(&home);

    assert!(matches!(keys.read(&account), KeyRead::NotFound));
    assert_eq!(bus.items(), 0, "a read never creates the item");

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
    assert_eq!(bus.items(), 1);

    let stored = found(keys.read(&account));
    assert!(matches!(
        keys.add(&account, &DataKey::new([0; 32])),
        KeyAdd::Duplicate
    ));
    assert_eq!(bus.items(), 1, "an add beside an item adds nothing");
    let after = found(keys.read(&account));
    assert_eq!(after.as_bytes(), stored.as_bytes(), "add never overwrites");

    let fresh = backend(&home, keys.clone());
    let doc = fresh.load().unwrap();
    assert_eq!(
        doc.values["mcp.github.env.GITHUB_TOKEN.3f9a1c07"]
            .value
            .as_str(),
        "ghp_throwaway"
    );
    assert!(matches!(keys.read(OTHER_ACCOUNT), KeyRead::NotFound));

    assert!(matches!(keys.delete(&account), KeyDelete::Deleted));
    assert!(matches!(keys.read(&account), KeyRead::NotFound));
    assert!(matches!(keys.delete(&account), KeyDelete::NotFound));
    assert_eq!(bus.items(), 0);
}

#[test]
#[ignore = "starts a private dbus-daemon and gnome-keyring-daemon; run with --ignored"]
fn two_items_for_one_account_read_as_the_older_and_neither_changes() {
    let bus = PrivateBus::with_keyring(Login::Unlocked);
    let keys = bus.store();
    let first = DataKey::new([1; 32]);
    assert!(matches!(keys.add(OTHER_ACCOUNT, &first), KeyAdd::Added));
    // `Created` counts seconds: the second item is newer by its time, not only by its path.
    std::thread::sleep(Duration::from_millis(1100));
    bus.add_raw_item(OTHER_ACCOUNT, &[2; 32]);
    assert_eq!(bus.items(), 2);

    for _ in 0..2 {
        assert_eq!(
            found(keys.read(OTHER_ACCOUNT)).as_bytes(),
            first.as_bytes(),
            "the older item wins"
        );
    }
    assert_eq!(bus.items(), 2, "a read never deletes the extra item");

    assert!(matches!(keys.delete(OTHER_ACCOUNT), KeyDelete::Deleted));
    assert_eq!(bus.items(), 0, "a delete removes every item of the account");
    assert!(matches!(keys.read(OTHER_ACCOUNT), KeyRead::NotFound));
}

#[test]
#[ignore = "starts a private dbus-daemon and gnome-keyring-daemon; run with --ignored"]
fn a_locked_keyring_whose_prompt_cannot_show_is_denied() {
    let bus = PrivateBus::with_keyring(Login::Unlocked);
    let keys = bus.store();
    assert!(matches!(
        keys.add(OTHER_ACCOUNT, &DataKey::new([1; 32])),
        KeyAdd::Added
    ));
    bus.lock_login();
    let fresh = "credentials-key:v1:11111111111111111111111111111111";

    let read = keys.read(OTHER_ACCOUNT);
    assert!(matches!(read, KeyRead::Denied), "{read:?}");
    let read = keys.read(fresh);
    assert!(
        matches!(read, KeyRead::Denied),
        "a missing item in a locked keyring is not NotFound: {read:?}"
    );
    let add = keys.add(fresh, &DataKey::new([2; 32]));
    assert!(matches!(add, KeyAdd::Denied), "{add:?}");
    let delete = keys.delete(OTHER_ACCOUNT);
    assert!(matches!(delete, KeyDelete::Denied), "{delete:?}");
    assert_eq!(bus.items(), 1);
}

#[test]
#[ignore = "starts a private dbus-daemon and gnome-keyring-daemon; run with --ignored"]
fn a_keyring_with_no_login_collection_is_no_session_and_creates_nothing() {
    let bus = PrivateBus::with_keyring(Login::Absent);
    let keys = bus.store();
    let read = keys.read(OTHER_ACCOUNT);
    assert!(matches!(read, KeyRead::NoSession), "{read:?}");
    let add = keys.add(OTHER_ACCOUNT, &DataKey::new([1; 32]));
    assert!(matches!(add, KeyAdd::NoSession), "{add:?}");
    assert_eq!(bus.items(), 0, "the session keyring is never used");
}

#[test]
#[ignore = "starts a private dbus-daemon; run with --ignored"]
fn no_bus_and_a_bus_without_a_secret_service_are_no_session() {
    let dir = tempfile::tempdir().unwrap();
    let missing = format!("unix:path={}", dir.path().join("missing").display());
    let bus = PrivateBus::start();
    for address in [missing.as_str(), bus.address.as_str()] {
        let keys = SecretServiceKeyStore::on_bus(address, Duration::from_secs(5));
        let read = keys.read(OTHER_ACCOUNT);
        assert!(matches!(read, KeyRead::NoSession), "{address}: {read:?}");
        let add = keys.add(OTHER_ACCOUNT, &DataKey::new([1; 32]));
        assert!(matches!(add, KeyAdd::NoSession), "{address}: {add:?}");
        let delete = keys.delete(OTHER_ACCOUNT);
        assert!(
            matches!(delete, KeyDelete::NoSession),
            "{address}: {delete:?}"
        );
    }
}
