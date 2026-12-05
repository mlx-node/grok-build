//! The agent's credential store: MCP OAuth state, secret MCP values and model API keys.
//!
//! ```text
//! open_default() ─► pinned per agent home ─► CredentialStore ─► load()            (no lock)
//!                   (env, [credentials] store,                  update(f)         (credentials.lock held:
//!                    build, allow_os_store, temp guard)                            read, f, write if changed)
//!                                                │
//!                       keychain: credentials.enc + one OS key item
//!                       file:     credentials.json, 0600
//!                       memory:   process memory (tests)
//! ```
//!
//! Invariants:
//! - Every write holds `$GROK_HOME/credentials.lock`. A lock that cannot be taken fails the write.
//! - A document that exists but cannot be read is an error, never an empty store. The one
//!   exception: `credentials.enc` whose key item is gone can never be read again; the first read
//!   or update renames it aside under the lock and starts empty, and the store reports the reset
//!   once.
//! - The data key is created only after an explicit `NotFound`, under the lock, add-only; a failed
//!   or slow keychain read never leads to a new key.
//! - OS key store calls run on their own thread; a caller waits at most 8 s.
//! - An explicit `keychain` request that cannot be met is an error, never the file.
//! - A keychain store that finds `credentials.json` moves its entries in under the lock (newer
//!   OAuth token wins) and deletes the plaintext file only after the encrypted write succeeded,
//!   and only while no file-store process is refreshing one of those entries.
//! - A file-store process refuses to read or write once `credentials.enc` exists.
//! - Errors and `Debug` output never carry a secret value.
//! - The old `mcp_credentials.json` is deleted, unread, on the first open of a home; the store
//!   reports that reset once.
//! - A deleted or moved-in plaintext file whose name was a link (or had other names) is never
//!   followed to its other copy; the store reports once where that copy stays.
//! - OAuth refreshes of one entry run one at a time across processes (`locks/mcp-refresh/`).
//! - `rekey` and `reset` run only on request (`mlx agent mcp secrets`), under the lock. `reset`
//!   deletes the encrypted files before the key item, so no file outlives its key by its doing.

#![deny(clippy::indexing_slicing)]

mod backend;
mod enc;
mod error;
mod key;
mod legacy;
mod linked;
mod lock;
mod model;
mod notice;
pub mod os;
mod select;
mod store;
#[cfg(test)]
mod test_logs;
mod values;

pub use error::{Result, SecretsError};
pub use legacy::{LEGACY_OAUTH_FILE, LEGACY_RESET_NOTICE};
pub use lock::{LOCK_FILE, REFRESH_LOCK_DIR, RefreshLock};
pub use model::{Credentials, OAuthEntry, StoredValue};
pub use notice::{PlaintextCopy, PlaintextHeld, StoreNotice};
pub use select::{
    STORE_ENV, Selection, SelectionReason, StoreKind, UnavailableReason, allow_os_store,
};
pub use store::{
    CredentialStore, KEY_RESET_NOTICE, KeyReset, Rekeyed, ResetReport, open_at, open_default,
    opened_default,
};
pub use values::{ValueBinding, new_model_key_ref, new_ref};
pub use zeroize::Zeroizing;

/// The plaintext document of the file backend, inside the agent home.
pub const PLAINTEXT_FILE: &str = "credentials.json";
/// The encrypted document of the keychain backend, inside the agent home.
pub const ENCRYPTED_FILE: &str = "credentials.enc";
