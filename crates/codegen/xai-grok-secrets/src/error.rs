use std::path::PathBuf;
use std::time::Duration;

use xai_grok_config::CredentialStoreSettingError;
use xai_grok_file_lock::LockError;

use crate::select::{STORE_ENV, UnavailableReason};

/// Every way the credential store can fail. No variant carries a secret value.
#[derive(Debug, thiserror::Error)]
pub enum SecretsError {
    #[error("no agent home: set $GROK_HOME or $HOME")]
    NoHome,
    #[error(transparent)]
    Setting(#[from] CredentialStoreSettingError),
    #[error("{STORE_ENV} must be \"keychain\", \"file\" or \"memory\", found \"{value}\"")]
    InvalidEnv { value: String },
    #[error(
        "the credential store is set to \"keychain\", but {}; set [credentials] store = \"file\" \
         to keep secrets in a 0600 file instead",
        .reason.describe()
    )]
    KeychainUnavailable { reason: UnavailableReason },
    #[error("the system keychain is locked; unlock it and try again")]
    Locked,
    #[error("access to the system keychain was denied")]
    Denied,
    #[error("the system keychain did not answer within {}s", .after.as_secs())]
    TimedOut { after: Duration },
    #[error(
        "the encrypted credential file belongs to another agent home; run \
         `mlx agent mcp secrets rekey` to use it here"
    )]
    Moved,
    #[error(
        "the system keychain no longer holds the key of {}; the MCP sign-ins and secret values in \
         it cannot be read and are set aside at the next change: sign in and set them again",
        .enc.display()
    )]
    Reset { enc: PathBuf },
    #[error("the system keychain failed: {detail}")]
    KeyStore { detail: String },
    #[error(
        "{} exists, but this process uses the file store; restart the agent so it opens the \
         keychain store",
        .enc.display()
    )]
    StoreChanged { enc: PathBuf },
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
            Self::Locked | Self::Denied | Self::TimedOut { .. } => "credentials_locked",
            Self::Moved => "credentials_moved",
            Self::Reset { .. } => "credentials_reset",
            Self::StoreChanged { .. } => "credentials_store_changed",
            Self::NoHome
            | Self::Setting(_)
            | Self::InvalidEnv { .. }
            | Self::KeychainUnavailable { .. }
            | Self::KeyStore { .. }
            | Self::Corrupt { .. }
            | Self::Io { .. }
            | Self::Lock(_) => "credentials_error",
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

pub type Result<T, E = SecretsError> = std::result::Result<T, E>;
