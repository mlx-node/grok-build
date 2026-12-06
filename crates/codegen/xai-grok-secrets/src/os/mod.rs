//! The OS key store seam: one item per agent home holding the 32-byte data key that encrypts
//! `credentials.enc`. Implementations block (the macOS read can show an unlock prompt), so callers
//! run them off the async runtime.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use zeroize::Zeroizing;

#[cfg(any(test, all(feature = "os-keychain", windows)))]
pub(crate) mod credman;
#[cfg(test)]
pub(crate) mod fake;
#[cfg(all(feature = "os-keychain", target_os = "linux"))]
pub(crate) mod linux;
#[cfg(all(feature = "os-keychain", target_os = "macos"))]
pub(crate) mod macos;
#[cfg(any(test, all(feature = "os-keychain", target_os = "linux")))]
pub(crate) mod secret_service;
#[cfg(all(feature = "os-keychain", windows))]
pub(crate) mod windows;

/// Service name of the key item.
pub const KEY_SERVICE: &str = "mlx-agent";

/// The data key. Wiped on drop; never printed.
#[derive(Clone)]
pub struct DataKey(Zeroizing<[u8; 32]>);

impl DataKey {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for DataKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DataKey(<redacted>)")
    }
}

/// What a read of the key item found. Only `NotFound` may lead to creating a key.
#[derive(Debug, Clone)]
pub enum KeyRead {
    Found(DataKey),
    NotFound,
    /// The keychain exists but is locked and could not be unlocked.
    Locked,
    /// This logon session has no credential store (Windows: a service or SSH key logon; Linux: no
    /// session bus, no Secret Service on it, or no login keyring).
    NoSession,
    /// The user or the system refused this binary access to the item.
    Denied,
    /// The store did not answer in time (an unanswered prompt, a hung service).
    TimedOut,
    /// Any other OS failure. `detail` holds the OS code and message, never key bytes.
    Failed {
        detail: String,
    },
}

impl KeyRead {
    /// `Found` and `NotFound` prove the store answered; anything else means it is unusable now.
    pub fn is_reachable(&self) -> bool {
        matches!(self, Self::Found(_) | Self::NotFound)
    }
}

/// What an add-only create of the key item did.
#[derive(Debug, Clone)]
pub enum KeyAdd {
    Added,
    /// Another process created the item first; read it again and use that key.
    Duplicate,
    Locked,
    NoSession,
    Denied,
    Failed {
        detail: String,
    },
}

/// What deleting the key item did.
#[derive(Debug, Clone)]
pub enum KeyDelete {
    Deleted,
    /// There was no item to delete.
    NotFound,
    Locked,
    NoSession,
    Denied,
    Failed {
        detail: String,
    },
}

/// How far the OS store protects the key from other processes of the same user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    /// A per-item access list: other apps get a prompt (macOS).
    Acl,
    /// Any process of the same user can read the item (Windows Credential Manager, the Linux
    /// Secret Service).
    UserReadable,
}

impl Protection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acl => "acl",
            Self::UserReadable => "user-readable",
        }
    }
}

/// An OS key store. `account` is always [`key_account`] of the agent home.
pub trait OsKeyStore: Send + Sync {
    fn read(&self, account: &str) -> KeyRead;
    /// Create the item; never overwrite an existing one.
    fn add(&self, account: &str, key: &DataKey) -> KeyAdd;
    /// Delete the item. Only `secrets reset` calls this, with the store lock held.
    fn delete(&self, account: &str) -> KeyDelete;
    fn protection(&self) -> Protection;
}

/// Whether this platform has an OS key store this crate can use, linked or not.
pub(crate) const PLATFORM_HAS_KEY_STORE: bool =
    cfg!(any(target_os = "macos", windows, target_os = "linux"));

/// The OS key store this build links: the login keychain on macOS, Credential Manager on Windows,
/// the Secret Service of the desktop session on Linux.
#[cfg(all(feature = "os-keychain", target_os = "macos"))]
pub(crate) fn platform_key_store() -> Option<Arc<dyn OsKeyStore>> {
    Some(Arc::new(self::macos::MacKeyStore::login()))
}

/// The OS key store this build links: the login keychain on macOS, Credential Manager on Windows,
/// the Secret Service of the desktop session on Linux.
#[cfg(all(feature = "os-keychain", windows))]
pub(crate) fn platform_key_store() -> Option<Arc<dyn OsKeyStore>> {
    Some(Arc::new(self::windows::WindowsKeyStore))
}

/// The OS key store this build links: the login keychain on macOS, Credential Manager on Windows,
/// the Secret Service of the desktop session on Linux.
#[cfg(all(feature = "os-keychain", target_os = "linux"))]
pub(crate) fn platform_key_store() -> Option<Arc<dyn OsKeyStore>> {
    Some(Arc::new(self::linux::SecretServiceKeyStore::session()))
}

/// No OS key store is linked: built without `os-keychain`, or a platform without one.
#[cfg(not(all(
    feature = "os-keychain",
    any(target_os = "macos", windows, target_os = "linux")
)))]
pub(crate) fn platform_key_store() -> Option<Arc<dyn OsKeyStore>> {
    None
}

const ACCOUNT_PREFIX: &str = "credentials-key:v1:";

/// Whether `account` has the form [`key_account`] gives, so an account read from a file can only
/// name one of this program's key items.
pub(crate) fn is_key_account(account: &str) -> bool {
    account.strip_prefix(ACCOUNT_PREFIX).is_some_and(|hex| {
        hex.len() == 32 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// Account of the key item for an agent home: `credentials-key:v1:<first 16 bytes of
/// blake3(canonical home), hex>`. Always derived from the home in use, never read from a file.
pub fn key_account(canonical_home: &Path) -> String {
    let hash = blake3::hash(canonical_home.as_os_str().as_encoded_bytes());
    let hex = hash.to_hex();
    let short = hex.get(..32).unwrap_or(hex.as_str());
    format!("{ACCOUNT_PREFIX}{short}")
}
