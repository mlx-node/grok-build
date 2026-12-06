use std::path::PathBuf;
use std::time::Duration;

use xai_grok_config::CredentialStoreSettingError;
use xai_grok_file_lock::LockError;

use crate::select::{STORE_ENV, UnavailableReason};

/// macOS answers "locked" (`errSecInteractionNotAllowed`) also when the keychain may not show its
/// access prompt (an SSH login, no GUI session), where unlocking alone does not help.
#[cfg(target_os = "macos")]
const LOCKED: &str = "the system keychain is locked or cannot show its access prompt in this \
                      session; unlock it (security unlock-keychain) or run mlx agent from the \
                      desktop session";
#[cfg(not(target_os = "macos"))]
const LOCKED: &str = "the system keychain is locked; unlock it and try again";

#[cfg(target_os = "linux")]
const NO_SESSION: &str = "the Secret Service (GNOME Keyring) is not available in this logon \
                          session: no D-Bus session bus, no Secret Service on it, or no login \
                          keyring yet (for example an SSH login with no desktop session); log in \
                          to the desktop session and run mlx agent there";
#[cfg(not(target_os = "linux"))]
const NO_SESSION: &str = "Windows Credential Manager is not available in this logon session (for \
                          example an SSH key logon or a service); run mlx agent from the desktop \
                          session";

/// GNOME Keyring dismisses an unlock prompt it cannot show (an SSH login with no desktop), which
/// reads the same as the user cancelling it.
#[cfg(target_os = "linux")]
const DENIED: &str = "the system keyring refused access, or its unlock prompt was dismissed or \
                      could not be shown (an SSH login with no desktop session cannot show it); \
                      unlock the login keyring in the desktop session and try again";
#[cfg(not(target_os = "linux"))]
const DENIED: &str = "access to the system keychain was denied";

/// Every way the credential store can fail. No variant carries a secret value.
#[derive(Debug, thiserror::Error)]
pub enum SecretsError {
    #[error("no agent home: set $GROK_HOME or $HOME")]
    NoHome,
    #[error(transparent)]
    Setting(#[from] CredentialStoreSettingError),
    #[error("{STORE_ENV} must be \"keychain\", \"file\" or \"memory\"")]
    InvalidEnv,
    #[error(
        "the credential store is set to \"keychain\", but {}; set [credentials] store = \"file\" \
         to keep secrets in a 0600 file instead",
        .reason.describe()
    )]
    KeychainUnavailable { reason: UnavailableReason },
    #[error("{LOCKED}")]
    Locked,
    /// The logon session has no OS key store, so unlocking cannot help: Windows
    /// (`ERROR_NO_SUCH_LOGON_SESSION`), and Linux (no session bus, no Secret Service on it, or no
    /// login keyring).
    #[error("{NO_SESSION}")]
    NoSession,
    #[error("{DENIED}")]
    Denied,
    #[error("the system keychain did not answer within {}s", .after.as_secs())]
    TimedOut { after: Duration },
    #[error(
        "the encrypted credential file belongs to another agent home; run \
         `mlx agent secrets rekey` to use it here"
    )]
    Moved,
    #[error(
        "the system keychain no longer holds the key of {}; the MCP sign-ins, secret values and \
         model API keys in it cannot be read and are set aside on the next try: sign in and set \
         them again",
        .enc.display()
    )]
    Reset { enc: PathBuf },
    #[error("the system keychain failed: {detail}")]
    KeyStore { detail: String },
    #[error(
        "the system keychain holds no key for the agent home that wrote {}, so it cannot be read \
         here; run `mlx agent secrets reset` to start an empty store",
        .enc.display()
    )]
    MovedKeyMissing { enc: PathBuf },
    #[error("{}", store_changed_message(.enc, *.explicit))]
    StoreChanged {
        enc: PathBuf,
        /// The file store was asked for (`[credentials] store` or the env), not picked by `auto`.
        explicit: bool,
    },
    #[error("{} is unreadable ({detail}); it was left as it is", .path.display())]
    Corrupt { path: PathBuf, detail: String },
    #[error("{}: {source}", .path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("credential store lock: {0}")]
    Lock(#[from] LockError),
}

impl SecretsError {
    /// Stable code for status surfaces (auth status, ACP, doctor).
    pub fn status(&self) -> &'static str {
        match self {
            Self::Locked | Self::NoSession | Self::Denied | Self::TimedOut { .. } => {
                "credentials_locked"
            }
            Self::Moved | Self::MovedKeyMissing { .. } => "credentials_moved",
            Self::Reset { .. } => "credentials_reset",
            Self::StoreChanged { .. } => "credentials_store_changed",
            Self::NoHome
            | Self::Setting(_)
            | Self::InvalidEnv
            | Self::KeychainUnavailable { .. }
            | Self::KeyStore { .. }
            | Self::Corrupt { .. }
            | Self::Io { .. }
            | Self::Lock(_) => "credentials_error",
        }
    }

    /// A stable code under [`Self::status`] where the status alone would send the user the wrong
    /// way: `no_session` is `credentials_locked`, but nothing is locked and unlocking cannot help.
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::NoSession => Some("no_session"),
            _ => None,
        }
    }

    /// Another process holds the store lock past the wait: nothing is broken, retry later.
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Lock(e) if e.is_busy())
    }

    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

fn store_changed_message(enc: &std::path::Path, explicit: bool) -> String {
    if explicit {
        format!(
            "{} exists, but the credential store is set to \"file\"; run `mlx agent secrets \
             reset` to delete the encrypted store and the sign-ins and values in it, or remove \
             the \"file\" setting ([credentials] store, {STORE_ENV}) to use it",
            enc.display()
        )
    } else {
        format!(
            "{} exists, but this process uses the file store; restart the agent so it opens the \
             keychain store",
            enc.display()
        )
    }
}

pub type Result<T, E = SecretsError> = std::result::Result<T, E>;
