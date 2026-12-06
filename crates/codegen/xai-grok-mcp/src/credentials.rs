//! MCP OAuth sign-ins in the agent's credential store ([`xai_grok_secrets`]), keyed by
//! `"<server>:<url>"`, and the rmcp `CredentialStore` adapter over them.
//!
//! The plain functions block (store lock, disk, OS key store); async code calls them through
//! `spawn_blocking`. Every failure is an error: an unreadable store never reads as "no sign-in".

use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use rmcp::transport::auth::{AuthError, CredentialRefreshGuard, StoredCredentials};
use url::Url;
use xai_grok_secrets::{CredentialStore, OAuthEntry, RefreshLock, SecretsError, StoreNotice};
use zeroize::Zeroizing;

use crate::rmcp;

/// A sign-in could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum McpCredentialError {
    #[error(transparent)]
    Store(#[from] SecretsError),
    #[error("the stored MCP sign-in of '{server}' is unreadable ({detail})")]
    Entry { server: String, detail: String },
    #[error("the MCP sign-in of '{server}' could not be stored ({detail})")]
    Encode { server: String, detail: String },
    #[error("credential store task failed: {0}")]
    Task(String),
}

impl McpCredentialError {
    /// Stable status code for auth status surfaces, e.g. `credentials_locked`.
    pub fn status(&self) -> &'static str {
        match self {
            Self::Store(e) => e.status(),
            Self::Entry { .. } | Self::Encode { .. } | Self::Task(_) => "credentials_error",
        }
    }

    /// A finer code under [`Self::status`], e.g. `no_session` ([`SecretsError::reason`]).
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Store(e) => e.reason(),
            Self::Entry { .. } | Self::Encode { .. } | Self::Task(_) => None,
        }
    }

    /// The store was read and holds an entry for the server, but the entry cannot be decoded.
    pub fn has_stored_entry(&self) -> bool {
        matches!(self, Self::Entry { .. })
    }

    fn into_auth_error(self) -> AuthError {
        AuthError::CredentialStoreError(self.to_string())
    }
}

type Result<T, E = McpCredentialError> = std::result::Result<T, E>;

/// How long a removal of sign-ins waits for a token refresh of one of them to save. Past it the
/// removal goes ahead; the refresh's save then finds the entry gone and does not store it again.
const REMOVAL_REFRESH_WAIT: Duration = Duration::from_secs(10);

/// The store key of one server's sign-in.
pub fn oauth_key(server_name: &str, server_url: &Url) -> String {
    format!("{server_name}:{server_url}")
}

/// The credential store of the live agent home.
pub fn open_store() -> Result<CredentialStore> {
    Ok(xai_grok_secrets::open_default()?)
}

/// What this process did to the credential store that the user has not been told yet (sign-ins
/// reset, a plaintext copy left behind), each once ([`CredentialStore::take_notices`]). Only a
/// store this process opened can owe one, so this never opens the store.
pub fn take_store_notices() -> Vec<StoreNotice> {
    xai_grok_secrets::opened_default()
        .map(|store| store.take_notices())
        .unwrap_or_default()
}

/// The stored sign-in of one server; `None` when it has none.
pub fn load_sign_in(server_name: &str, server_url: &Url) -> Result<Option<StoredCredentials>> {
    load_sign_in_in(&open_store()?, server_name, server_url)
}

/// Why [`remove_sign_in_with`] failed, and whether `commit` took effect.
#[derive(Debug)]
pub enum SignInRemovalError<E> {
    /// The store could not be locked or read; `commit` did not run and nothing changed.
    NotRemoved(McpCredentialError),
    /// `commit` failed; the sign-in is still stored.
    Commit(E),
    /// `commit` took effect, but the store could not be written: the sign-in is still stored.
    Kept(McpCredentialError),
}

/// Remove the sign-in of a server definition that `commit` removes: the one stored under
/// `server_name` and `server_url`, and only if `commit` succeeds and `still_used`, asked after it,
/// finds no other definition of that name at that URL. A sign-in is keyed by name and URL for the
/// whole agent home, so another config, scope or tool that defines the same server keeps signing in
/// with it, and sign-ins of the name at other URLs are not this definition's. `server_url` is
/// `None` for a definition that has no sign-in (not HTTP, or its URL is not known yet).
///
/// `commit` runs under the store lock after the store was read and before it is written, so a
/// failed `commit` leaves the sign-in in place and no sign-in of that server can be saved in
/// between. Returns whether a sign-in was removed.
pub fn remove_sign_in_with<E>(
    server_name: &str,
    server_url: Option<&Url>,
    commit: impl FnOnce() -> Result<(), E>,
    still_used: impl FnOnce(&Url) -> bool,
) -> Result<bool, SignInRemovalError<E>> {
    let store = open_store().map_err(SignInRemovalError::NotRemoved)?;
    remove_sign_in_with_in(
        &store,
        server_name,
        server_url,
        REMOVAL_REFRESH_WAIT,
        commit,
        still_used,
    )
}

/// Remove every sign-in of `server_name` (any URL) that a remove left behind when its config
/// write landed and its store write failed. The store keys carry no scope, so the caller must
/// first check that no config still defines the server. Returns the URLs of the removed sign-ins.
pub fn remove_leftover_sign_ins(server_name: &str) -> Result<Vec<String>> {
    remove_leftover_sign_ins_in(&open_store()?, server_name, REMOVAL_REFRESH_WAIT)
}

/// The access token of the stored sign-in, if any. Off the async runtime.
pub(crate) async fn stored_access_token(
    server_name: &str,
    server_url: &str,
) -> Result<Option<String>> {
    let Ok(url) = Url::parse(server_url) else {
        return Ok(None);
    };
    let name = server_name.to_string();
    tokio::task::spawn_blocking(move || {
        Ok(access_token_secret(load_sign_in(&name, &url)?.as_ref()))
    })
    .await
    .map_err(|e| McpCredentialError::Task(e.to_string()))?
}

fn load_sign_in_in(
    store: &CredentialStore,
    server_name: &str,
    server_url: &Url,
) -> Result<Option<StoredCredentials>> {
    let document = store.load()?;
    document
        .oauth
        .get(&oauth_key(server_name, server_url))
        .map(|entry| decode(server_name, entry))
        .transpose()
}

/// What a save ends.
enum SaveOf {
    /// A sign-in or token exchange: the entry is created or replaced.
    SignIn,
    /// A refresh, which started from the stored entry holding `loaded_refresh_token`: it only
    /// replaces that entry while it still holds that token, so a removal or reset that ran while
    /// the refresh was in flight stays, and a sign-in made meanwhile is kept.
    Refresh {
        loaded_refresh_token: Option<Zeroizing<String>>,
    },
    /// rmcp drops the tokens of the sign-in a load found bound to another issuer and keeps its
    /// portable client ID: like a clear, it replaces the entry only while it still is the one
    /// `loaded` describes, so a sign-in saved or removed in between stays as it is.
    TokensDropped { loaded: LoadedSignIn },
}

/// A save older than the stored entry (by `token_received_at`) is skipped: a slow writer must not
/// roll a rotated refresh token back (`invalid_grant` on its next use).
fn save_sign_in_in(
    store: &CredentialStore,
    server_name: &str,
    server_url: &Url,
    credentials: &StoredCredentials,
    save_of: SaveOf,
) -> Result<()> {
    let key = oauth_key(server_name, server_url);
    let entry = OAuthEntry::from_value(credentials).map_err(|e| McpCredentialError::Encode {
        server: server_name.to_string(),
        detail: json_error_detail(&e),
    })?;
    store.update(|document| {
        if let SaveOf::Refresh {
            loaded_refresh_token,
        } = &save_of
        {
            let still_loaded = document
                .oauth
                .get(&key)
                .and_then(|entry| decode(server_name, entry).ok())
                .is_some_and(|stored| {
                    refresh_token_secret(&stored).as_deref() == loaded_refresh_token.as_deref()
                });
            if !still_loaded {
                tracing::info!(
                    server = server_name,
                    "mcp credentials: skipping the save of a refresh whose sign-in was removed or replaced"
                );
                return Ok(());
            }
        }
        if let SaveOf::TokensDropped { loaded } = &save_of
            && !holds_loaded(document, &key, server_name, Some(loaded))
        {
            tracing::info!(
                server = server_name,
                "mcp credentials: keeping a sign-in saved or removed after the load that found its \
                 issuer changed"
            );
            return Ok(());
        }
        let stored = match document.oauth.get(&key).map(|e| decode(server_name, e)) {
            Some(Ok(stored)) => Some(stored),
            Some(Err(e)) => {
                tracing::warn!(server = server_name, error = %e, "replacing an unreadable MCP sign-in");
                None
            }
            None => None,
        };
        if disk_entry_is_newer(stored.as_ref(), credentials) {
            tracing::info!(
                server = server_name,
                "mcp credentials: skipping stale save (stored entry is newer)"
            );
            return Ok(());
        }
        document.oauth.insert(key, entry);
        Ok(())
    })
}

/// rmcp clears a sign-in it found stale after a load; the entry goes only while it is still the
/// one that load found, so a sign-in saved in between stays.
fn clear_sign_in_in(
    store: &CredentialStore,
    server_name: &str,
    server_url: &Url,
    loaded: Option<&LoadedSignIn>,
) -> Result<()> {
    let key = oauth_key(server_name, server_url);
    store.update(|document| {
        if holds_loaded(document, &key, server_name, loaded) {
            document.oauth.remove(&key);
        } else if document.oauth.contains_key(&key) {
            tracing::info!(
                server = server_name,
                "mcp credentials: keeping a sign-in saved after the load that found it stale"
            );
        }
        Ok(())
    })
}

/// Whether the entry under `key` is still the sign-in `loaded` describes; `false` with nothing
/// loaded.
fn holds_loaded(
    document: &xai_grok_secrets::Credentials,
    key: &str,
    server_name: &str,
    loaded: Option<&LoadedSignIn>,
) -> bool {
    loaded.is_some_and(|loaded| {
        document
            .oauth
            .get(key)
            .and_then(|entry| decode(server_name, entry).ok())
            .is_some_and(|stored| loaded.is(&stored))
    })
}

fn remove_sign_in_with_in<E>(
    store: &CredentialStore,
    server_name: &str,
    server_url: Option<&Url>,
    refresh_wait: Duration,
    commit: impl FnOnce() -> Result<(), E>,
    still_used: impl FnOnce(&Url) -> bool,
) -> Result<bool, SignInRemovalError<E>> {
    enum Step<E> {
        Store(SecretsError),
        Commit(E),
    }
    impl<E> From<SecretsError> for Step<E> {
        fn from(e: SecretsError) -> Self {
            Self::Store(e)
        }
    }

    let key = server_url.map(|url| oauth_key(server_name, url));
    let _refreshes = match &key {
        Some(key) => hold_refreshes(store, server_name, |stored| stored == key, refresh_wait),
        None => Vec::new(),
    };
    let mut committed = false;
    let result = store.update(|document| {
        commit().map_err(Step::Commit)?;
        committed = true;
        let (Some(url), Some(key)) = (server_url, &key) else {
            return Ok(false);
        };
        if !document.oauth.contains_key(key) {
            return Ok(false);
        }
        if still_used(url) {
            tracing::info!(
                server = server_name,
                "mcp credentials: keeping the sign-in of a removed server that another definition \
                 of that name and URL still uses"
            );
            return Ok(false);
        }
        Ok::<_, Step<E>>(document.oauth.remove(key).is_some())
    });
    result.map_err(|step| match step {
        Step::Commit(e) => SignInRemovalError::Commit(e),
        Step::Store(e) if committed => SignInRemovalError::Kept(e.into()),
        Step::Store(e) => SignInRemovalError::NotRemoved(e.into()),
    })
}

fn remove_leftover_sign_ins_in(
    store: &CredentialStore,
    server_name: &str,
    refresh_wait: Duration,
) -> Result<Vec<String>> {
    let _refreshes = hold_refreshes(
        store,
        server_name,
        |key| sign_in_url_of(key, server_name).is_some(),
        refresh_wait,
    );
    Ok(store.update(|document| Ok::<_, SecretsError>(drop_sign_ins_of(document, server_name)))?)
}

/// The refresh locks of the stored sign-ins of `server_name` whose keys `removed` picks, taken
/// before the update that removes them (refresh lock, then `credentials.lock`, as a refresh takes
/// them), waiting at most `wait` in all. A refresh in flight saves first; one that is still running
/// when the wait ends, or whose lock cannot be taken, saves after the removal and finds its entry
/// gone ([`save_sign_in_in`]). An unreadable store holds nothing: the update reports it.
fn hold_refreshes(
    store: &CredentialStore,
    server_name: &str,
    removed: impl Fn(&str) -> bool,
    wait: Duration,
) -> Vec<RefreshLock> {
    let Ok(document) = store.load() else {
        return Vec::new();
    };
    let deadline = Instant::now() + wait;
    document
        .oauth
        .keys()
        .filter(|key| removed(key))
        .filter_map(|key| {
            let left = deadline.saturating_duration_since(Instant::now());
            match store.lock_oauth_refresh_for_removal(key, left) {
                Ok(lock) => Some(lock),
                Err(e) => {
                    tracing::warn!(
                        server = server_name,
                        error = %e,
                        "removing an MCP sign-in while its refresh may still run"
                    );
                    None
                }
            }
        })
        .collect()
}

/// Drop the entries of `server_name` and return their URLs. A key is `"<server>:<url>"` and the
/// URL starts with its HTTP scheme, so a server named `"<server>:<more>"` keeps its entries.
fn drop_sign_ins_of(
    document: &mut xai_grok_secrets::Credentials,
    server_name: &str,
) -> Vec<String> {
    let mut removed = Vec::new();
    document
        .oauth
        .retain(|key, _| match sign_in_url_of(key, server_name) {
            Some(url) => {
                removed.push(url.to_string());
                false
            }
            None => true,
        });
    removed
}

fn sign_in_url_of<'k>(key: &'k str, server_name: &str) -> Option<&'k str> {
    let url = key.strip_prefix(server_name)?.strip_prefix(':')?;
    (url.starts_with("https://") || url.starts_with("http://")).then_some(url)
}

fn decode(server_name: &str, entry: &OAuthEntry) -> Result<StoredCredentials> {
    entry.to_value().map_err(|e| McpCredentialError::Entry {
        server: server_name.to_string(),
        detail: json_error_detail(&e),
    })
}

/// serde's own message can quote the offending value, which may be a token.
fn json_error_detail(error: &serde_json::Error) -> String {
    let kind = match error.classify() {
        serde_json::error::Category::Io => "write error",
        serde_json::error::Category::Syntax => "invalid JSON",
        serde_json::error::Category::Data => "unexpected shape",
        serde_json::error::Category::Eof => "truncated JSON",
    };
    format!("{kind} at line {} column {}", error.line(), error.column())
}

/// `true` when the stored entry is strictly newer than `incoming` by `token_received_at`.
/// A missing timestamp on either side is "not newer": tokens without expiry still save.
fn disk_entry_is_newer(existing: Option<&StoredCredentials>, incoming: &StoredCredentials) -> bool {
    match (
        existing.and_then(|e| e.token_received_at),
        incoming.token_received_at,
    ) {
        (Some(existing), Some(incoming)) => existing > incoming,
        _ => false,
    }
}

/// Last access token an adapter served.
/// Reauth compares the store against this to tell a fresh token apart from one this client already failed with.
#[derive(Clone, Debug, Default)]
pub(crate) struct ObservedAccessToken(Arc<parking_lot::Mutex<Option<String>>>);

impl ObservedAccessToken {
    pub(crate) fn snapshot(&self) -> Option<String> {
        self.0.lock().clone()
    }

    pub(crate) fn record(&self, token: Option<String>) {
        *self.0.lock() = token;
    }
}

fn access_token_secret(creds: Option<&StoredCredentials>) -> Option<String> {
    use oauth2::TokenResponse as _;
    creds
        .and_then(|c| c.token_response.as_ref())
        .map(|t| t.access_token().secret().clone())
}

fn refresh_token_secret(creds: &StoredCredentials) -> Option<Zeroizing<String>> {
    use oauth2::TokenResponse as _;
    creds
        .token_response
        .as_ref()
        .and_then(|t| t.refresh_token())
        .map(|t| Zeroizing::new(t.secret().clone()))
}

/// What tells one stored sign-in from the next: its tokens and when they were received.
/// `token_received_at` is in whole seconds and a provider may issue no refresh token, so two
/// sign-ins made in one second can differ in their access tokens alone.
struct LoadedSignIn {
    access_token: Option<Zeroizing<String>>,
    refresh_token: Option<Zeroizing<String>>,
    token_received_at: Option<u64>,
}

impl LoadedSignIn {
    fn of(creds: &StoredCredentials) -> Self {
        Self {
            access_token: access_token_of(creds).map(|t| Zeroizing::new(t.to_owned())),
            refresh_token: refresh_token_secret(creds),
            token_received_at: creds.token_received_at,
        }
    }

    fn is(&self, stored: &StoredCredentials) -> bool {
        access_token_of(stored) == self.access_token.as_deref().map(String::as_str)
            && refresh_token_secret(stored).as_deref() == self.refresh_token.as_deref()
            && stored.token_received_at == self.token_received_at
    }
}

fn access_token_of(creds: &StoredCredentials) -> Option<&str> {
    use oauth2::TokenResponse as _;
    creds
        .token_response
        .as_ref()
        .map(|t| t.access_token().secret().as_str())
}

/// The refresh behind the guard rmcp holds now.
#[derive(Default)]
struct RefreshInFlight {
    /// rmcp drops its guard when its future is dropped, but the save runs on the blocking pool
    /// and outlives that; the save holds the lock until the rotated token is stored.
    lock: Weak<RefreshLock>,
    /// The refresh token the last load found; under a guard, that of the entry the refresh
    /// started from.
    loaded_refresh_token: Option<Zeroizing<String>>,
}

/// rmcp's view of one server's sign-in. Every load records the served token in `observed`.
/// Refreshes hold the server's refresh lock from the load through the save, so processes sharing
/// the store spend a rotating refresh token once.
pub struct McpCredentialStoreAdapter {
    server_name: String,
    server_url: Url,
    observed: ObservedAccessToken,
    /// `None`: the store of the live agent home, opened on each call.
    store: Option<CredentialStore>,
    refresh: parking_lot::Mutex<RefreshInFlight>,
    /// The sign-in the last load found, if any.
    loaded: parking_lot::Mutex<Option<LoadedSignIn>>,
}

impl McpCredentialStoreAdapter {
    pub fn new(server_name: String, server_url: Url) -> Self {
        Self {
            server_name,
            server_url,
            observed: ObservedAccessToken::default(),
            store: None,
            refresh: parking_lot::Mutex::default(),
            loaded: parking_lot::Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_store(server_name: &str, server_url: &Url, store: CredentialStore) -> Self {
        Self {
            server_name: server_name.to_string(),
            server_url: server_url.clone(),
            observed: ObservedAccessToken::default(),
            store: Some(store),
            refresh: parking_lot::Mutex::default(),
            loaded: parking_lot::Mutex::default(),
        }
    }

    pub(crate) fn observed(&self) -> ObservedAccessToken {
        self.observed.clone()
    }

    /// Run `f` on the store off the async runtime; every failure becomes rmcp's store error,
    /// which callers keep apart from "authorization required".
    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&CredentialStore, &str, &Url) -> Result<T> + Send + 'static,
    ) -> std::result::Result<T, AuthError> {
        let name = self.server_name.clone();
        let url = self.server_url.clone();
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let store = match store {
                Some(store) => store,
                None => open_store()?,
            };
            f(&store, &name, &url)
        })
        .await
        .map_err(|e| McpCredentialError::Task(e.to_string()))
        .and_then(|result| result)
        .map_err(McpCredentialError::into_auth_error)
    }
}

#[async_trait::async_trait]
impl rmcp::transport::auth::CredentialStore for McpCredentialStoreAdapter {
    async fn load(&self) -> std::result::Result<Option<StoredCredentials>, AuthError> {
        let creds = self.blocking(load_sign_in_in).await?;
        self.observed.record(access_token_secret(creds.as_ref()));
        // rmcp's refresh loads once under its guard and refreshes from what it found; a save
        // under the guard reads this back.
        self.refresh.lock().loaded_refresh_token = creds.as_ref().and_then(refresh_token_secret);
        *self.loaded.lock() = creds.as_ref().map(LoadedSignIn::of);
        Ok(creds)
    }

    async fn save(&self, credentials: StoredCredentials) -> std::result::Result<(), AuthError> {
        // rmcp saves once per refresh guard; any other save is a sign-in, or the drop of stale
        // tokens.
        let RefreshInFlight {
            lock,
            loaded_refresh_token,
        } = std::mem::take(&mut *self.refresh.lock());
        let refresh_lock = lock.upgrade();
        let save_of = if refresh_lock.is_some() {
            SaveOf::Refresh {
                loaded_refresh_token,
            }
        } else if credentials.token_response.is_none()
            && let Some(loaded) = self.loaded.lock().take()
        {
            // rmcp saves no tokens over a sign-in its load found only to drop those tokens.
            SaveOf::TokensDropped { loaded }
        } else {
            SaveOf::SignIn
        };
        self.blocking(move |store, name, url| {
            let saved = save_sign_in_in(store, name, url, &credentials, save_of);
            drop(refresh_lock);
            saved
        })
        .await
    }

    async fn clear(&self) -> std::result::Result<(), AuthError> {
        let loaded = self.loaded.lock().take();
        self.blocking(move |store, name, url| clear_sign_in_in(store, name, url, loaded.as_ref()))
            .await
    }

    async fn acquire_refresh_guard(
        &self,
    ) -> std::result::Result<Option<CredentialRefreshGuard>, AuthError> {
        let lock = Arc::new(
            self.blocking(|store, name, url| Ok(store.lock_oauth_refresh(&oauth_key(name, url))?))
                .await?,
        );
        *self.refresh.lock() = RefreshInFlight {
            lock: Arc::downgrade(&lock),
            loaded_refresh_token: None,
        };
        Ok(Some(CredentialRefreshGuard::new(lock)))
    }
}

#[cfg(test)]
#[path = "credentials_tests.rs"]
mod tests;
