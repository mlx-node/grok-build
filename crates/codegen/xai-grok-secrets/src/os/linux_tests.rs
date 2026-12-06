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

const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const LOGIN_PATH: &str = "/org/freedesktop/secrets/collection/login";
const PROMPT_PATH: &str = "/org/freedesktop/secrets/prompt/p1";

fn item_path(n: u32) -> String {
    format!("{LOGIN_PATH}/{n}")
}

fn object_path(path: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(path).unwrap()
}

fn object_paths(paths: &[String]) -> Vec<OwnedObjectPath> {
    paths.iter().map(|path| object_path(path)).collect()
}

/// What the fake Secret Service answers.
#[derive(Default)]
struct FakeState {
    /// Item paths `SearchItems` lists as unlocked, in this order.
    unlocked: Vec<String>,
    locked: Vec<String>,
    keyring_locked: bool,
    /// `Some(dismissed)`: `Prompt` answers `Completed(dismissed)`; `None`: it never answers.
    answer: Option<bool>,
    /// Items an accepted prompt lists from then on, as if another program added them meanwhile.
    added_during_prompt: Vec<String>,
    dismissed: bool,
    deleted: Vec<String>,
    search_never_answers: bool,
}

type Shared = Arc<parking_lot::Mutex<FakeState>>;

/// An item of the fake: its number in the login keyring, `Created`, and the byte its key repeats.
struct Stored {
    n: u32,
    created: u64,
    byte: u8,
    /// `GetSecret` answers `NoSuchObject` this many times first.
    gone_reads: usize,
    gone_on_delete: bool,
}

impl Stored {
    fn new(n: u32, created: u64, byte: u8) -> Self {
        Self {
            n,
            created,
            byte,
            gone_reads: 0,
            gone_on_delete: false,
        }
    }
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.Secret.Error")]
enum FakeError {
    #[zbus(error)]
    ZBus(zbus::Error),
    NoSuchObject(String),
}

/// `GetSecret`'s one out-arg, `(oayays)`.
#[derive(Serialize, Type)]
struct SecretReply {
    session: OwnedObjectPath,
    parameters: Vec<u8>,
    value: Vec<u8>,
    content_type: String,
}

struct FakeService(Shared);

#[zbus::interface(name = "org.freedesktop.Secret.Service")]
impl FakeService {
    fn open_session(
        &self,
        _algorithm: String,
        _input: OwnedValue,
    ) -> (Value<'static>, OwnedObjectPath) {
        (
            Value::from(""),
            object_path("/org/freedesktop/secrets/session/s1"),
        )
    }

    async fn search_items(
        &self,
        _attributes: HashMap<String, String>,
    ) -> (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) {
        let (never, unlocked, locked) = {
            let state = self.0.lock();
            (
                state.search_never_answers,
                object_paths(&state.unlocked),
                object_paths(&state.locked),
            )
        };
        if never {
            std::future::pending::<()>().await;
        }
        (unlocked, locked)
    }

    fn unlock(&self, _objects: Vec<OwnedObjectPath>) -> (Vec<OwnedObjectPath>, OwnedObjectPath) {
        (Vec::new(), object_path(PROMPT_PATH))
    }

    fn read_alias(&self, _name: String) -> OwnedObjectPath {
        object_path(LOGIN_PATH)
    }
}

struct FakeCollection(Shared);

#[zbus::interface(name = "org.freedesktop.Secret.Collection")]
impl FakeCollection {
    #[zbus(property)]
    fn locked(&self) -> bool {
        self.0.lock().keyring_locked
    }
}

struct FakeItem {
    state: Shared,
    path: String,
    created: u64,
    key: [u8; 32],
    gone_reads: parking_lot::Mutex<usize>,
    gone_on_delete: bool,
}

#[zbus::interface(name = "org.freedesktop.Secret.Item")]
impl FakeItem {
    fn get_secret(&self, session: OwnedObjectPath) -> Result<(SecretReply,), FakeError> {
        let mut gone = self.gone_reads.lock();
        if *gone > 0 {
            *gone -= 1;
            return Err(FakeError::NoSuchObject(self.path.clone()));
        }
        Ok((SecretReply {
            session,
            parameters: Vec::new(),
            value: self.key.to_vec(),
            content_type: CONTENT_TYPE.to_owned(),
        },))
    }

    fn delete(&self) -> Result<OwnedObjectPath, FakeError> {
        let mut state = self.state.lock();
        state.unlocked.retain(|path| *path != self.path);
        state.locked.retain(|path| *path != self.path);
        if self.gone_on_delete {
            return Err(FakeError::NoSuchObject(self.path.clone()));
        }
        state.deleted.push(self.path.clone());
        Ok(object_path(NONE))
    }

    #[zbus(property)]
    fn created(&self) -> u64 {
        self.created
    }
}

struct FakePrompt(Shared);

#[zbus::interface(name = "org.freedesktop.Secret.Prompt")]
impl FakePrompt {
    async fn prompt(
        &self,
        _window_id: String,
        #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let answer = {
            let mut state = self.0.lock();
            if state.answer == Some(false) {
                state.keyring_locked = false;
                let locked = std::mem::take(&mut state.locked);
                let added = std::mem::take(&mut state.added_during_prompt);
                state.unlocked.extend(locked.into_iter().chain(added));
            }
            state.answer
        };
        if let Some(dismissed) = answer {
            Self::completed(&emitter, dismissed, Value::from("")).await?;
        }
        Ok(())
    }

    fn dismiss(&self) {
        self.0.lock().dismissed = true;
    }

    #[zbus(signal)]
    async fn completed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        dismissed: bool,
        result: Value<'_>,
    ) -> zbus::Result<()>;
}

/// A Secret Service of the test's own on a private bus, for answers GNOME Keyring cannot be made
/// to give: items listed out of age order, items that go away between the search and the call, a
/// prompt nobody answers or that ends after another program added the item, a call that never
/// returns.
struct FakeSecretService {
    state: Shared,
    _connection: Connection,
}

impl FakeSecretService {
    fn serve(bus: &PrivateBus, state: FakeState, items: Vec<Stored>) -> Self {
        let state = Arc::new(parking_lot::Mutex::new(state));
        let mut builder = zbus::connection::Builder::address(bus.address.as_str())
            .unwrap()
            .name(SECRETS_NAME)
            .unwrap()
            .serve_at(SERVICE_PATH, FakeService(state.clone()))
            .unwrap()
            .serve_at(LOGIN_PATH, FakeCollection(state.clone()))
            .unwrap()
            .serve_at(PROMPT_PATH, FakePrompt(state.clone()))
            .unwrap();
        for item in items {
            let path = item_path(item.n);
            builder = builder
                .serve_at(
                    object_path(&path),
                    FakeItem {
                        state: state.clone(),
                        path: path.clone(),
                        created: item.created,
                        key: [item.byte; 32],
                        gone_reads: parking_lot::Mutex::new(item.gone_reads),
                        gone_on_delete: item.gone_on_delete,
                    },
                )
                .unwrap();
        }
        let connection = async_io::block_on(builder.build()).unwrap();
        Self {
            state,
            _connection: connection,
        }
    }
}

/// `call` on its own thread; `None` when it has not returned after `wait`.
fn within_wait<T: Send + 'static>(
    wait: Duration,
    call: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(call());
    });
    receiver.recv_timeout(wait).ok()
}

#[test]
#[ignore = "starts a private dbus-daemon; run with --ignored"]
fn the_oldest_item_is_read_wherever_the_search_lists_it() {
    let bus = PrivateBus::start();
    let _fake = FakeSecretService::serve(
        &bus,
        FakeState {
            unlocked: vec![item_path(2), item_path(1), item_path(3)],
            ..FakeState::default()
        },
        vec![
            Stored::new(1, 3, 1),
            Stored::new(2, 7, 2),
            Stored::new(3, 9, 3),
        ],
    );
    let read = bus.store().read(OTHER_ACCOUNT);
    assert_eq!(found(read).as_bytes(), &[1; 32]);
}

#[test]
#[ignore = "starts a private dbus-daemon; run with --ignored"]
fn an_item_that_goes_away_during_a_read_is_read_once_more_then_fails() {
    let bus = PrivateBus::start();
    let _fake = FakeSecretService::serve(
        &bus,
        FakeState {
            unlocked: vec![item_path(1)],
            ..FakeState::default()
        },
        vec![Stored {
            gone_reads: 3,
            ..Stored::new(1, 3, 1)
        }],
    );
    let keys = bus.store();
    let read = keys.read(OTHER_ACCOUNT);
    assert!(
        matches!(&read, KeyRead::Failed { detail } if detail.contains("twice")),
        "gone on both tries: {read:?}"
    );
    assert_eq!(
        found(keys.read(OTHER_ACCOUNT)).as_bytes(),
        &[1; 32],
        "gone on the first try only"
    );
}

#[test]
#[ignore = "starts a private dbus-daemon; run with --ignored"]
fn a_delete_skips_an_item_that_went_away_and_removes_the_others() {
    let bus = PrivateBus::start();
    let fake = FakeSecretService::serve(
        &bus,
        FakeState {
            unlocked: vec![item_path(1), item_path(2)],
            ..FakeState::default()
        },
        vec![
            Stored {
                gone_on_delete: true,
                ..Stored::new(1, 3, 1)
            },
            Stored::new(2, 7, 2),
        ],
    );
    let keys = bus.store();
    let delete = keys.delete(OTHER_ACCOUNT);
    assert!(matches!(delete, KeyDelete::Deleted), "{delete:?}");
    assert_eq!(fake.state.lock().deleted, vec![item_path(2)]);
    let delete = keys.delete(OTHER_ACCOUNT);
    assert!(matches!(delete, KeyDelete::NotFound), "{delete:?}");
}

#[test]
#[ignore = "starts a private dbus-daemon; run with --ignored"]
fn an_unlock_prompt_nobody_answers_is_dismissed_and_reads_as_locked() {
    let bus = PrivateBus::start();
    let fake = FakeSecretService::serve(
        &bus,
        FakeState {
            locked: vec![item_path(1)],
            ..FakeState::default()
        },
        vec![Stored::new(1, 3, 1)],
    );
    let keys = SecretServiceKeyStore::on_bus(&bus.address, Duration::from_millis(200));
    let started = Instant::now();
    let read = keys.read(OTHER_ACCOUNT);
    assert!(matches!(read, KeyRead::Locked), "{read:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(fake.state.lock().dismissed, "the prompt was taken down");
}

#[test]
#[ignore = "starts a private dbus-daemon; run with --ignored"]
fn an_item_added_while_the_keyring_unlocks_is_read_not_reported_missing() {
    let bus = PrivateBus::start();
    let _fake = FakeSecretService::serve(
        &bus,
        FakeState {
            keyring_locked: true,
            answer: Some(false),
            added_during_prompt: vec![item_path(1)],
            ..FakeState::default()
        },
        vec![Stored::new(1, 3, 1)],
    );
    let read = bus.store().read(OTHER_ACCOUNT);
    assert_eq!(found(read).as_bytes(), &[1; 32]);
}

#[test]
#[ignore = "starts a private dbus-daemon and waits out the call timeout; run with --ignored"]
fn a_secret_service_that_never_answers_times_out() {
    let bus = PrivateBus::start();
    let _fake = FakeSecretService::serve(
        &bus,
        FakeState {
            search_never_answers: true,
            ..FakeState::default()
        },
        Vec::new(),
    );
    let keys = bus.store();
    let read = within_wait(KEY_WAIT + Duration::from_secs(10), move || {
        keys.read(OTHER_ACCOUNT)
    });
    assert!(matches!(read, Some(KeyRead::TimedOut)), "{read:?}");
}

/// A socket that accepts but never answers the D-Bus handshake.
#[test]
fn a_bus_that_never_finishes_the_handshake_times_out() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("bus");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let keys = SecretServiceKeyStore::on_bus(
        &format!("unix:path={}", socket.display()),
        Duration::from_secs(5),
    );
    let read = within_wait(KEY_WAIT + Duration::from_secs(10), move || {
        keys.read(OTHER_ACCOUNT)
    });
    assert!(matches!(read, Some(KeyRead::TimedOut)), "{read:?}");
}

/// A socket in front of a [`PrivateBus`] that passes everything both ways until the client asks
/// the bus who owns a name (`GetNameOwner`, which zbus sends with no call timeout when a proxy
/// subscribes to a signal). That call and all after it are dropped, with both sockets left open:
/// a bus daemon that stopped answering.
struct StallingBus {
    address: String,
    stalled: Arc<std::sync::atomic::AtomicBool>,
    _dir: tempfile::TempDir,
}

impl StallingBus {
    fn in_front_of(bus: &PrivateBus) -> Self {
        use std::os::unix::net::{UnixListener, UnixStream};
        use std::sync::atomic::{AtomicBool, Ordering};

        const MARKER: &[u8] = b"GetNameOwner";
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stalling");
        let listener = UnixListener::bind(&socket).unwrap();
        let daemon = bus.dir.path().join("bus");
        let stalled = Arc::new(AtomicBool::new(false));
        let seen = stalled.clone();
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(client) = client else { return };
                let upstream = UnixStream::connect(&daemon).unwrap();
                let (mut from_daemon, mut to_client) =
                    (upstream.try_clone().unwrap(), client.try_clone().unwrap());
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut from_daemon, &mut to_client);
                });
                let (mut from_client, mut to_daemon) = (client, upstream);
                let seen = seen.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 8192];
                    let mut held = false;
                    loop {
                        let n = match from_client.read(&mut buf) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        held |= buf[..n].windows(MARKER.len()).any(|w| w == MARKER);
                        if held {
                            seen.store(true, Ordering::SeqCst);
                        } else if to_daemon.write_all(&buf[..n]).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        Self {
            address: format!("unix:path={}", socket.display()),
            stalled,
            _dir: dir,
        }
    }
}

/// An add that meets a locked keyring subscribes to the unlock prompt's answer before it shows
/// the prompt. A bus that stops answering right then ends the add in the call wait: the add holds
/// the store lock until it returns.
#[test]
#[ignore = "starts a private dbus-daemon and waits out the call timeout; run with --ignored"]
fn a_bus_that_stops_answering_while_a_prompt_subscribes_ends_the_add_in_the_call_wait() {
    let bus = PrivateBus::start();
    let _fake = FakeSecretService::serve(
        &bus,
        FakeState {
            keyring_locked: true,
            ..FakeState::default()
        },
        Vec::new(),
    );
    let stalling = StallingBus::in_front_of(&bus);
    let keys = SecretServiceKeyStore::on_bus(&stalling.address, Duration::from_secs(5));
    let started = Instant::now();
    let added = within_wait(KEY_WAIT + Duration::from_secs(10), move || {
        keys.add(OTHER_ACCOUNT, &DataKey::new([1; 32]))
    });
    assert!(
        stalling.stalled.load(std::sync::atomic::Ordering::SeqCst),
        "the bus stopped at the subscription"
    );
    assert!(
        matches!(&added, Some(KeyAdd::Failed { detail }) if detail.contains("did not answer")),
        "{added:?}"
    );
    assert!(started.elapsed() < KEY_WAIT + Duration::from_secs(5));
}
