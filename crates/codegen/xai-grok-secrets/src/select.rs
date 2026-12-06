//! Which backend a process uses. Decided once per agent home and pinned for the life of the process.
//!
//! The OS store is used only when all of these hold: the platform has one (the macOS keychain,
//! Windows Credential Manager, the Linux Secret Service), the build links it (feature
//! `os-keychain`), the binary's `main()` called [`allow_os_store`], and the agent home is not under
//! a temp directory. Test binaries and library users never call
//! `allow_os_store`, and test homes live under the temp dir, so neither can reach the user's keychain.

use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use xai_grok_config::CredentialStoreSetting;

use crate::ENCRYPTED_FILE;
use crate::error::{Result, SecretsError};
use crate::key::{KEY_WAIT, KeyFetcher};
use crate::os::{OsKeyStore, PLATFORM_HAS_KEY_STORE, key_account, platform_key_store};

#[cfg(test)]
#[path = "select_tests.rs"]
mod tests;

/// Overrides `[credentials] store`: `keychain`, `file` or `memory`. Empty counts as unset.
pub const STORE_ENV: &str = "MLX_AGENT_CREDENTIALS_STORE";

static OS_STORE_ALLOWED: AtomicBool = AtomicBool::new(false);

/// Let this process use the OS key store. Only the shipped binary's `main()` calls this.
pub fn allow_os_store() {
    OS_STORE_ALLOWED.store(true, Ordering::SeqCst);
}

fn os_store_allowed() -> bool {
    OS_STORE_ALLOWED.load(Ordering::SeqCst)
}

/// The backend in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreKind {
    /// `credentials.enc`, encrypted with a key held in the OS key store.
    Keychain,
    /// `credentials.json`, mode 0600.
    File,
    /// Process memory; tests only.
    Memory,
}

impl StoreKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keychain => "keychain",
            Self::File => "file",
            Self::Memory => "memory",
        }
    }
}

/// Why the OS key store cannot be used by this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnavailableReason {
    /// No supported OS store on this platform (not macOS, Windows or Linux).
    Platform,
    /// This binary was built without one.
    NotBuilt,
    /// The program never called [`allow_os_store`] (tests, library use).
    NotAllowed,
    /// The agent home is under a temp directory.
    TempHome,
}

impl UnavailableReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Platform => "platform",
            Self::NotBuilt => "not-built",
            Self::NotAllowed => "not-allowed",
            Self::TempHome => "temp-home",
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Self::Platform => "this platform has no supported keychain",
            Self::NotBuilt => "this build has no keychain support",
            Self::NotAllowed => "this program does not use the keychain",
            Self::TempHome => "the agent home is inside a temp directory",
        }
    }
}

/// Why a backend was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionReason {
    /// Named by [`STORE_ENV`].
    Env,
    /// Named by `[credentials] store`.
    Setting,
    /// `auto` picked the OS key store.
    Default,
    /// `auto` fell to the file: the OS key store cannot be used here.
    Unavailable(UnavailableReason),
    /// `auto` fell to the file: no encrypted store exists yet and the OS key store did not answer.
    KeychainUnreachable,
}

impl SelectionReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::Setting => "setting",
            Self::Default => "default",
            Self::Unavailable(reason) => reason.as_str(),
            Self::KeychainUnreachable => "keychain-unreachable",
        }
    }
}

/// The backend to build, with the key access the keychain backend needs.
pub(crate) enum Backing {
    Keychain(Arc<KeyFetcher>),
    File,
    Memory,
}

/// The pinned decision for one agent home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub kind: StoreKind,
    pub reason: SelectionReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    Auto,
    Keychain,
    File,
    Memory,
}

impl From<CredentialStoreSetting> for Request {
    fn from(setting: CredentialStoreSetting) -> Self {
        match setting {
            CredentialStoreSetting::Auto => Self::Auto,
            CredentialStoreSetting::Keychain => Self::Keychain,
            CredentialStoreSetting::File => Self::File,
        }
    }
}

fn env_request(raw: Option<OsString>) -> Result<Option<Request>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    match raw.to_str() {
        Some("") => Ok(None),
        Some("keychain") => Ok(Some(Request::Keychain)),
        Some("file") => Ok(Some(Request::File)),
        Some("memory") => Ok(Some(Request::Memory)),
        _ => Err(SecretsError::InvalidEnv),
    }
}

/// The OS key item of one agent home, or why this process cannot reach it.
pub(crate) type OsKey = Result<Arc<KeyFetcher>, UnavailableReason>;

/// Decide the backend for `canonical_home`. `setting` is read only when [`STORE_ENV`] is unset.
/// Also returns the home's key item access whatever the backend, for `secrets reset`.
pub(crate) fn select(
    canonical_home: &Path,
    setting: impl FnOnce() -> Result<CredentialStoreSetting>,
) -> Result<(Backing, Selection, OsKey)> {
    let (request, explicit) = match env_request(std::env::var_os(STORE_ENV))? {
        Some(request) => (request, SelectionReason::Env),
        None => (Request::from(setting()?), SelectionReason::Setting),
    };
    let availability = os_availability(
        PLATFORM_HAS_KEY_STORE,
        platform_key_store(),
        os_store_allowed(),
        is_under_temp_dir(canonical_home),
    )
    .map(|store| KeyFetcher::new(store, key_account(canonical_home), KEY_WAIT));
    let encrypted = canonical_home.join(ENCRYPTED_FILE);
    let encrypted_exists = match std::fs::symlink_metadata(&encrypted) {
        Ok(_) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => return Err(SecretsError::io(encrypted, e)),
    };
    let os_key = availability.clone();
    let (backing, selection) = decide(request, explicit, availability, encrypted_exists)?;
    Ok((backing, selection, os_key))
}

/// The OS key store if this process may use it, checked in a fixed order so the reason is stable.
fn os_availability(
    platform_supported: bool,
    store: Option<Arc<dyn OsKeyStore>>,
    allowed: bool,
    temp_home: bool,
) -> Result<Arc<dyn OsKeyStore>, UnavailableReason> {
    if !platform_supported {
        return Err(UnavailableReason::Platform);
    }
    let Some(store) = store else {
        return Err(UnavailableReason::NotBuilt);
    };
    if !allowed {
        return Err(UnavailableReason::NotAllowed);
    }
    if temp_home {
        return Err(UnavailableReason::TempHome);
    }
    Ok(store)
}

fn decide(
    request: Request,
    explicit: SelectionReason,
    availability: Result<Arc<KeyFetcher>, UnavailableReason>,
    encrypted_exists: bool,
) -> Result<(Backing, Selection)> {
    let chosen = |backing: Backing, reason| {
        let kind = match &backing {
            Backing::Keychain(_) => StoreKind::Keychain,
            Backing::File => StoreKind::File,
            Backing::Memory => StoreKind::Memory,
        };
        Ok((backing, Selection { kind, reason }))
    };
    match request {
        Request::Memory => chosen(Backing::Memory, explicit),
        Request::File => chosen(Backing::File, explicit),
        // An explicit request is never quietly turned into plaintext.
        Request::Keychain => match availability {
            Ok(key) => chosen(Backing::Keychain(key), explicit),
            Err(reason) => Err(SecretsError::KeychainUnavailable { reason }),
        },
        Request::Auto => match availability {
            Err(reason) => chosen(Backing::File, SelectionReason::Unavailable(reason)),
            // Once the encrypted store exists, a locked or denied keychain is the backend's error to
            // report; falling back here would hide those secrets behind an empty plaintext store.
            Ok(key) if encrypted_exists => chosen(Backing::Keychain(key), SelectionReason::Default),
            // First run: one read, waited on for at most `KEY_WAIT`. A found key or an explicit
            // NotFound proves the store answers; the key is kept for the backend, so a found key
            // is never read (and prompted for) twice.
            Ok(key) => {
                if key.read().is_reachable() {
                    chosen(Backing::Keychain(key), SelectionReason::Default)
                } else {
                    chosen(Backing::File, SelectionReason::KeychainUnreachable)
                }
            }
        },
    }
}

/// Absolute, symlink-free form of `home`. Missing trailing components are appended to the
/// canonical form of the deepest ancestor that exists, so the result is stable before and after
/// the home is created.
pub(crate) fn canonical_home(home: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(home).map_err(|e| SecretsError::io(home, e))?;
    let mut existing = absolute.as_path();
    let mut missing = Vec::new();
    loop {
        if let Ok(mut canonical) = dunce::canonicalize(existing) {
            canonical.extend(missing.iter().rev());
            return Ok(canonical);
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_owned());
                existing = parent;
            }
            _ => return Ok(absolute),
        }
    }
}

/// Whether `canonical_home` sits under the process temp dir or a well-known temp root.
fn is_under_temp_dir(canonical_home: &Path) -> bool {
    let mut roots = vec![std::env::temp_dir()];
    if cfg!(unix) {
        roots.extend(
            [
                "/tmp",
                "/private/tmp",
                "/var/folders",
                "/private/var/folders",
            ]
            .map(PathBuf::from),
        );
    }
    is_under_any(canonical_home, &roots)
}

/// A root that is a whole filesystem (`TMPDIR=/`) is skipped: it would cover every home.
fn is_under_any(canonical_home: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| {
        let canonical = canonical_home_lossy(root);
        [root.as_path(), canonical.as_path()]
            .into_iter()
            .any(|root| root.parent().is_some() && canonical_home.starts_with(root))
    })
}

fn canonical_home_lossy(path: &Path) -> PathBuf {
    canonical_home(path).unwrap_or_else(|_| path.to_path_buf())
}
