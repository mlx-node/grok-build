//! The key item in the Secret Service of the desktop session (GNOME Keyring), over D-Bus.
//!
//! The item lives in the default keyring (normally "Login"), labeled like the macOS item, with the
//! attributes `service` and `account`; the secret is the 32 raw key bytes. The session is `plain`:
//! GNOME Keyring has no per-program access list, so any program of the user can already call
//! `GetSecret`, and encrypting the hop over the bus would protect nothing more.
//!
//! zbus's async API runs inside `async_io::block_on` on the key store thread, because its blocking
//! API waits for a prompt's answer with no deadline, and an add or delete holds the store lock
//! until it returns.
//!
//! ```text
//! read    search ─► none ─► default keyring ready? ─► search again ─► none ─► NotFound
//!                 ─► unlock the matches ─► the oldest ─► GetSecret
//!                     (the item went away ─► the whole read once more)
//! add     search ─► any ─► Duplicate
//!                ─► default keyring ready ─► CreateItem ─► Added
//! delete  search ─► unlock the matches ─► Delete every one ─► Deleted / NotFound
//!
//! default keyring ready: alias "default" is "/" ─► NoSession; locked ─► Unlock + prompt
//! prompt: Completed ─► go on; dismissed ─► Denied; no answer in 120 s ─► Dismiss, Locked
//! ```

use std::collections::HashMap;
use std::future::Future;
use std::io::ErrorKind;
use std::time::Duration;

use futures_util::future::{Either, select};
use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use zbus::proxy::CacheProperties;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Type, Value};
use zbus::{Connection, DBusError};
use zeroize::Zeroize;

use super::secret_service::{
    Failure, PromptEnd, call_failure, connect_failure, key_from_secret, oldest, prompt_failure,
};
use super::{DataKey, KEY_SERVICE, KeyAdd, KeyDelete, KeyRead, OsKeyStore, Protection};
use crate::key::KEY_WAIT;

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;

const LABEL: &str = "mlx-agent credentials key";
const CONTENT_TYPE: &str = "application/octet-stream";
/// How long an unlock prompt may stay open before it is dismissed.
const PROMPT_WAIT: Duration = Duration::from_secs(120);
/// The object path the Secret Service returns for "no object": no prompt, no default keyring.
const NONE: &str = "/";

#[zbus::proxy(
    interface = "org.freedesktop.Secret.Service",
    default_service = "org.freedesktop.secrets",
    default_path = "/org/freedesktop/secrets",
    gen_blocking = false
)]
trait Service {
    fn open_session(
        &self,
        algorithm: &str,
        input: &Value<'_>,
    ) -> zbus::Result<(OwnedValue, OwnedObjectPath)>;

    fn search_items(
        &self,
        attributes: HashMap<&str, &str>,
    ) -> zbus::Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>)>;

    fn unlock(
        &self,
        objects: &[OwnedObjectPath],
    ) -> zbus::Result<(Vec<OwnedObjectPath>, OwnedObjectPath)>;

    fn read_alias(&self, name: &str) -> zbus::Result<OwnedObjectPath>;
}

#[zbus::proxy(
    interface = "org.freedesktop.Secret.Collection",
    default_service = "org.freedesktop.secrets",
    gen_blocking = false
)]
trait Collection {
    fn create_item(
        &self,
        properties: HashMap<&str, Value<'_>>,
        secret: &SecretIn<'_>,
        replace: bool,
    ) -> zbus::Result<(OwnedObjectPath, OwnedObjectPath)>;

    #[zbus(property)]
    fn locked(&self) -> zbus::Result<bool>;
}

#[zbus::proxy(
    interface = "org.freedesktop.Secret.Item",
    default_service = "org.freedesktop.secrets",
    gen_blocking = false
)]
trait Item {
    fn get_secret(&self, session: &ObjectPath<'_>) -> zbus::Result<SecretOut>;

    fn delete(&self) -> zbus::Result<OwnedObjectPath>;

    #[zbus(property)]
    fn created(&self) -> zbus::Result<u64>;
}

#[zbus::proxy(
    interface = "org.freedesktop.Secret.Prompt",
    default_service = "org.freedesktop.secrets",
    gen_blocking = false
)]
trait Prompt {
    fn prompt(&self, window_id: &str) -> zbus::Result<()>;

    fn dismiss(&self) -> zbus::Result<()>;

    #[zbus(signal)]
    fn completed(&self, dismissed: bool, result: Value<'_>) -> zbus::Result<()>;
}

/// A secret sent to the service, `(oayays)`: session, algorithm parameters, value, content type.
#[derive(Serialize, Type)]
struct SecretIn<'a> {
    session: ObjectPath<'a>,
    parameters: &'a [u8],
    value: &'a [u8],
    content_type: &'a str,
}

/// A secret returned by the service, `(oayays)`; only the value is used.
#[derive(Deserialize, Type)]
struct SecretOut {
    _session: OwnedObjectPath,
    _parameters: Vec<u8>,
    value: Vec<u8>,
    _content_type: String,
}

/// The key items a search found, in unlocked and locked keyrings.
struct Matches {
    unlocked: Vec<OwnedObjectPath>,
    locked: Vec<OwnedObjectPath>,
}

impl Matches {
    fn is_empty(&self) -> bool {
        self.unlocked.is_empty() && self.locked.is_empty()
    }
}

enum Bus {
    /// `DBUS_SESSION_BUS_ADDRESS`, else `$XDG_RUNTIME_DIR/bus`, else `/run/user/<uid>/bus`.
    Session,
    #[cfg(test)]
    Address(String),
}

pub(crate) struct SecretServiceKeyStore {
    bus: Bus,
    prompt_wait: Duration,
}

impl SecretServiceKeyStore {
    /// The Secret Service on the session bus of this login.
    pub(crate) fn session() -> Self {
        Self {
            bus: Bus::Session,
            prompt_wait: PROMPT_WAIT,
        }
    }

    /// The Secret Service on the bus at `address`.
    #[cfg(test)]
    pub(crate) fn on_bus(address: &str, prompt_wait: Duration) -> Self {
        Self {
            bus: Bus::Address(address.to_owned()),
            prompt_wait,
        }
    }

    /// One connection per OS call, dropped after it. zbus's method timeout does not cover the
    /// connect and the handshake, so the whole build is bounded too.
    async fn connect(&self) -> Result<Connection, Failure> {
        let builder = match &self.bus {
            Bus::Session => zbus::connection::Builder::session(),
            #[cfg(test)]
            Bus::Address(address) => zbus::connection::Builder::address(address.as_str()),
        }
        .map_err(|e| connect_error(&e))?;
        match within(KEY_WAIT, builder.method_timeout(KEY_WAIT).build()).await {
            Some(Ok(connection)) => Ok(connection),
            Some(Err(e)) => Err(connect_error(&e)),
            None => Err(Failure::TimedOut),
        }
    }

    async fn read_once(&self, account: &str) -> Result<KeyRead, Failure> {
        let connection = self.connect().await?;
        let service = service(&connection).await?;
        let (_, session) = service
            .open_session("plain", &Value::from(""))
            .await
            .map_err(call_error)?;
        let mut matches = search(&service, account).await?;
        if matches.is_empty() {
            // NotFound is answered only once the default keyring is unlocked. Search already
            // lists items in locked keyrings, so this is not about finding the item: the add that
            // follows a NotFound must not meet a locked keyring, and a login whose unlock prompt
            // cannot show (SSH with no desktop) must read as unreachable, so `auto` on a fresh
            // home picks the file store, as on macOS and Windows.
            default_collection(&connection, &service, self.prompt_wait).await?;
            matches = search(&service, account).await?;
            if matches.is_empty() {
                return Ok(KeyRead::NotFound);
            }
        }
        let items = unlock_all(&connection, &service, matches, self.prompt_wait).await?;
        let path = oldest_item(&connection, items).await?;
        let secret = item(&connection, &path)
            .await?
            .get_secret(&ObjectPath::from(&session))
            .await
            .map_err(call_error)?;
        let mut value = secret.value;
        let read = key_from_secret(&value);
        value.zeroize();
        Ok(read)
    }

    /// The Secret Service has no create-only mode: `CreateItem` with `replace = false` still adds
    /// a second item beside one with the same attributes (GNOME Keyring compares them only when
    /// `replace` is true). The search runs first, and the agent home's store lock, which every
    /// writer of this account takes, is held until this call returns, so the search and the
    /// create cannot interleave with another writer.
    async fn add_once(&self, account: &str, key: &DataKey) -> Result<KeyAdd, Failure> {
        let connection = self.connect().await?;
        let service = service(&connection).await?;
        let (_, session) = service
            .open_session("plain", &Value::from(""))
            .await
            .map_err(call_error)?;
        if !search(&service, account).await?.is_empty() {
            return Ok(KeyAdd::Duplicate);
        }
        let keyring = default_collection(&connection, &service, self.prompt_wait).await?;
        let secret = SecretIn {
            session: ObjectPath::from(&session),
            parameters: &[],
            value: key.as_bytes(),
            content_type: CONTENT_TYPE,
        };
        let (_, prompt) = collection(&connection, &keyring)
            .await?
            .create_item(properties(account), &secret, false)
            .await
            .map_err(call_error)?;
        run_prompt(&connection, &prompt, self.prompt_wait).await?;
        Ok(KeyAdd::Added)
    }

    async fn delete_once(&self, account: &str) -> Result<KeyDelete, Failure> {
        let connection = self.connect().await?;
        let service = service(&connection).await?;
        let matches = search(&service, account).await?;
        if matches.is_empty() {
            return Ok(KeyDelete::NotFound);
        }
        let mut deleted = 0usize;
        for path in unlock_all(&connection, &service, matches, self.prompt_wait).await? {
            let removed = match item(&connection, &path).await?.delete().await {
                Ok(prompt) => run_prompt(&connection, &prompt, self.prompt_wait).await,
                Err(e) => Err(call_error(e)),
            };
            match removed {
                Ok(()) => deleted += 1,
                // Deleted by someone else in the meantime.
                Err(Failure::Gone) => {}
                Err(failure) => return Err(failure),
            }
        }
        Ok(if deleted > 0 {
            KeyDelete::Deleted
        } else {
            KeyDelete::NotFound
        })
    }
}

impl OsKeyStore for SecretServiceKeyStore {
    fn read(&self, account: &str) -> KeyRead {
        async_io::block_on(async {
            match self.read_once(account).await {
                Err(Failure::Gone) => self.read_once(account).await,
                read => read,
            }
        })
        .unwrap_or_else(Failure::read)
    }

    fn add(&self, account: &str, key: &DataKey) -> KeyAdd {
        async_io::block_on(self.add_once(account, key)).unwrap_or_else(Failure::add)
    }

    fn delete(&self, account: &str) -> KeyDelete {
        async_io::block_on(self.delete_once(account)).unwrap_or_else(Failure::delete)
    }

    fn protection(&self) -> Protection {
        Protection::UserReadable
    }
}

fn attributes(account: &str) -> HashMap<&str, &str> {
    HashMap::from([("service", KEY_SERVICE), ("account", account)])
}

fn properties(account: &str) -> HashMap<&'static str, Value<'_>> {
    HashMap::from([
        ("org.freedesktop.Secret.Item.Label", Value::from(LABEL)),
        (
            "org.freedesktop.Secret.Item.Attributes",
            Value::from(attributes(account)),
        ),
    ])
}

async fn search(service: &ServiceProxy<'_>, account: &str) -> Result<Matches, Failure> {
    let (unlocked, locked) = service
        .search_items(attributes(account))
        .await
        .map_err(call_error)?;
    Ok(Matches { unlocked, locked })
}

/// The default keyring, unlocked. Never the `session` keyring, which lives only in memory.
async fn default_collection(
    connection: &Connection,
    service: &ServiceProxy<'_>,
    prompt_wait: Duration,
) -> Result<OwnedObjectPath, Failure> {
    let keyring = service.read_alias("default").await.map_err(call_error)?;
    if keyring.as_str() == NONE {
        return Err(Failure::NoSession);
    }
    if collection(connection, &keyring)
        .await?
        .locked()
        .await
        .map_err(call_error)?
    {
        let (_, prompt) = service
            .unlock(std::slice::from_ref(&keyring))
            .await
            .map_err(call_error)?;
        run_prompt(connection, &prompt, prompt_wait).await?;
    }
    Ok(keyring)
}

/// Every match, after unlocking the locked ones, so the pick does not depend on lock state.
async fn unlock_all(
    connection: &Connection,
    service: &ServiceProxy<'_>,
    matches: Matches,
    prompt_wait: Duration,
) -> Result<Vec<OwnedObjectPath>, Failure> {
    if !matches.locked.is_empty() {
        let (_, prompt) = service.unlock(&matches.locked).await.map_err(call_error)?;
        run_prompt(connection, &prompt, prompt_wait).await?;
    }
    Ok(matches.unlocked.into_iter().chain(matches.locked).collect())
}

/// The one item, or the oldest of several. Extras are never changed here: a wrong pick fails
/// closed, because `credentials.enc` then fails its tag and is left as it is.
async fn oldest_item(
    connection: &Connection,
    items: Vec<OwnedObjectPath>,
) -> Result<OwnedObjectPath, Failure> {
    if items.len() > 1 {
        let mut dated = Vec::with_capacity(items.len());
        for path in &items {
            let created = item(connection, path)
                .await?
                .created()
                .await
                .map_err(call_error)?;
            dated.push((path.as_str().to_owned(), created));
        }
        tracing::warn!(
            items = items.len(),
            "the Secret Service holds more than one key item for this agent home; the oldest is \
             used"
        );
        let pick = oldest(&dated).ok_or_else(no_item)?;
        return items.into_iter().nth(pick).ok_or_else(no_item);
    }
    items.into_iter().next().ok_or_else(no_item)
}

fn no_item() -> Failure {
    Failure::Failed {
        detail: "the Secret Service search returned no item".to_owned(),
    }
}

/// Run the prompt at `path` ("/" means none) on the connection that asked for it: GNOME Keyring
/// lets only that connection call `Prompt`.
async fn run_prompt(
    connection: &Connection,
    path: &OwnedObjectPath,
    wait: Duration,
) -> Result<(), Failure> {
    if path.as_str() == NONE {
        return Ok(());
    }
    let prompt = PromptProxy::builder(connection)
        .path(path.clone())
        .map_err(call_error)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(call_error)?;
    // Subscribed before `Prompt`, so an answer that comes at once is not missed. Bounded here: the
    // subscription asks the bus who owns the service with no call timeout, and an add or delete
    // holds the store lock until it returns. Nothing is shown yet, so there is nothing to dismiss.
    let completed = within(KEY_WAIT, prompt.receive_completed())
        .await
        .ok_or(Failure::TimedOut)?
        .map_err(call_error)?;
    prompt.prompt("").await.map_err(call_error)?;
    let answers = completed.map(|signal| {
        signal
            .args()
            .map(|args| args.dismissed)
            .map_err(|e| e.to_string())
    });
    let end = prompt_end(answers, wait).await;
    if matches!(end, PromptEnd::Unanswered) {
        // Takes the dialog down; the answer is the same whatever this call returns.
        let _ = prompt.dismiss().await;
    }
    prompt_failure(end).map_or(Ok(()), Err)
}

/// How a prompt ended, from its `Completed(dismissed)` answers, waiting at most `wait`.
pub(crate) async fn prompt_end(
    completed: impl Stream<Item = Result<bool, String>>,
    wait: Duration,
) -> PromptEnd {
    let mut completed = std::pin::pin!(completed);
    match within(wait, completed.next()).await {
        Some(Some(Ok(false))) => PromptEnd::Completed,
        Some(Some(Ok(true))) => PromptEnd::Dismissed,
        Some(Some(Err(detail))) => PromptEnd::Broken(detail),
        Some(None) => PromptEnd::Broken("the prompt ended with no answer".to_owned()),
        None => PromptEnd::Unanswered,
    }
}

/// `future`'s output, or `None` once `wait` has passed.
async fn within<T>(wait: Duration, future: impl Future<Output = T>) -> Option<T> {
    let future = std::pin::pin!(future);
    let timer = std::pin::pin!(async_io::Timer::after(wait));
    match select(future, timer).await {
        Either::Left((output, _)) => Some(output),
        Either::Right(_) => None,
    }
}

async fn service(connection: &Connection) -> Result<ServiceProxy<'static>, Failure> {
    ServiceProxy::builder(connection)
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(call_error)
}

async fn collection(
    connection: &Connection,
    path: &OwnedObjectPath,
) -> Result<CollectionProxy<'static>, Failure> {
    CollectionProxy::builder(connection)
        .path(path.clone())
        .map_err(call_error)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(call_error)
}

async fn item(
    connection: &Connection,
    path: &OwnedObjectPath,
) -> Result<ItemProxy<'static>, Failure> {
    ItemProxy::builder(connection)
        .path(path.clone())
        .map_err(call_error)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(call_error)
}

fn connect_error(error: &zbus::Error) -> Failure {
    let kind = match error {
        zbus::Error::Connection(io, _) | zbus::Error::InputOutput(io) => Some(io.kind()),
        _ => None,
    };
    connect_failure(kind, error.to_string())
}

fn call_error(error: zbus::Error) -> Failure {
    let timed_out =
        matches!(&error, zbus::Error::InputOutput(io) if io.kind() == ErrorKind::TimedOut);
    let name = match &error {
        zbus::Error::MethodError(name, _, _) => Some(name.as_str().to_owned()),
        zbus::Error::FDO(fdo) => Some(fdo.name().as_str().to_owned()),
        _ => None,
    };
    call_failure(name.as_deref(), timed_out, error.to_string())
}
