//! What a failed Secret Service call over D-Bus means for the key item. Plain error names and I/O
//! kinds, so the mapping is tested on every platform.

use std::io::ErrorKind;

use zeroize::Zeroize;

use super::{DataKey, KeyAdd, KeyDelete, KeyRead};
use crate::key::KEY_WAIT;

#[cfg(test)]
#[path = "secret_service_tests.rs"]
mod tests;

/// No program owns `org.freedesktop.secrets` and none can be started for it.
pub(crate) const SERVICE_UNKNOWN: &str = "org.freedesktop.DBus.Error.ServiceUnknown";
pub(crate) const NAME_HAS_NO_OWNER: &str = "org.freedesktop.DBus.Error.NameHasNoOwner";
pub(crate) const NO_REPLY: &str = "org.freedesktop.DBus.Error.NoReply";
pub(crate) const TIMEOUT: &str = "org.freedesktop.DBus.Error.Timeout";
pub(crate) const TIMED_OUT: &str = "org.freedesktop.DBus.Error.TimedOut";
pub(crate) const IS_LOCKED: &str = "org.freedesktop.Secret.Error.IsLocked";
pub(crate) const ACCESS_DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied";
pub(crate) const KEYRING_DENIED: &str = "org.gnome.keyring.Error.Denied";
pub(crate) const NO_SUCH_OBJECT: &str = "org.freedesktop.Secret.Error.NoSuchObject";
pub(crate) const UNKNOWN_OBJECT: &str = "org.freedesktop.DBus.Error.UnknownObject";

/// Why a Secret Service call did not give the answer it was made for.
#[derive(Debug)]
pub(crate) enum Failure {
    /// No session bus, no Secret Service on it, or no default keyring yet.
    NoSession,
    Locked,
    /// The user dismissed the unlock prompt, the service could not show it, or it refused.
    Denied,
    TimedOut,
    /// The object went away between the search and the call.
    Gone,
    Failed {
        detail: String,
    },
}

/// How a Secret Service prompt ended.
#[derive(Debug)]
pub(crate) enum PromptEnd {
    Completed,
    /// `Completed(dismissed = true)`: the user cancelled, or the service could not show it.
    Dismissed,
    /// No answer within the wait; the prompt was dismissed by us.
    Unanswered,
    /// The signal could not be read, or the stream ended with no answer.
    Broken(String),
}

/// A connection to the session bus that could not be made.
pub(crate) fn connect_failure(kind: Option<ErrorKind>, detail: String) -> Failure {
    match kind {
        // No socket at the session bus address, or nothing listening on it.
        Some(ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Failure::NoSession,
        Some(ErrorKind::TimedOut) => Failure::TimedOut,
        _ => Failure::Failed { detail },
    }
}

/// A method call that failed with the D-Bus error `error_name`, or with no reply at all.
pub(crate) fn call_failure(
    error_name: Option<&str>,
    io_timed_out: bool,
    detail: String,
) -> Failure {
    if io_timed_out {
        return Failure::TimedOut;
    }
    match error_name {
        Some(SERVICE_UNKNOWN | NAME_HAS_NO_OWNER) => Failure::NoSession,
        Some(NO_REPLY | TIMEOUT | TIMED_OUT) => Failure::TimedOut,
        Some(IS_LOCKED) => Failure::Locked,
        Some(ACCESS_DENIED | KEYRING_DENIED) => Failure::Denied,
        Some(NO_SUCH_OBJECT | UNKNOWN_OBJECT) => Failure::Gone,
        _ => Failure::Failed { detail },
    }
}

/// The failure behind a prompt's end; `None` when the user went through with it.
pub(crate) fn prompt_failure(end: PromptEnd) -> Option<Failure> {
    match end {
        PromptEnd::Completed => None,
        PromptEnd::Dismissed => Some(Failure::Denied),
        PromptEnd::Unanswered => Some(Failure::Locked),
        PromptEnd::Broken(detail) => Some(Failure::Failed { detail }),
    }
}

/// Index of the oldest item of `(object path, Created)` pairs: the smallest creation time, then the
/// smallest path, so every process picks the same one whatever order the service lists them in.
pub(crate) fn oldest(items: &[(String, u64)]) -> Option<usize> {
    items
        .iter()
        .enumerate()
        .min_by(|(_, (a_path, a_created)), (_, (b_path, b_created))| {
            a_created.cmp(b_created).then_with(|| a_path.cmp(b_path))
        })
        .map(|(index, _)| index)
}

/// The key in a secret's value.
pub(crate) fn key_from_secret(value: &[u8]) -> KeyRead {
    match <[u8; 32]>::try_from(value) {
        Ok(mut bytes) => {
            let key = DataKey::new(bytes);
            bytes.zeroize();
            KeyRead::Found(key)
        }
        Err(_) => KeyRead::Failed {
            detail: format!("the key item holds {} bytes, not 32", value.len()),
        },
    }
}

fn no_answer() -> String {
    format!(
        "the Secret Service did not answer within {} s",
        KEY_WAIT.as_secs()
    )
}

impl Failure {
    /// What a read reports. `Gone` reaches here only when the read already ran a second time.
    pub(crate) fn read(self) -> KeyRead {
        match self {
            Self::NoSession => KeyRead::NoSession,
            Self::Locked => KeyRead::Locked,
            Self::Denied => KeyRead::Denied,
            Self::TimedOut => KeyRead::TimedOut,
            Self::Gone => KeyRead::Failed {
                detail: "the key item was deleted while it was read, twice".to_owned(),
            },
            Self::Failed { detail } => KeyRead::Failed { detail },
        }
    }

    /// What an add reports.
    pub(crate) fn add(self) -> KeyAdd {
        match self {
            Self::NoSession => KeyAdd::NoSession,
            Self::Locked => KeyAdd::Locked,
            Self::Denied => KeyAdd::Denied,
            Self::TimedOut => KeyAdd::Failed {
                detail: no_answer(),
            },
            Self::Gone => KeyAdd::Failed {
                detail: "the default keyring was deleted while the key item was added".to_owned(),
            },
            Self::Failed { detail } => KeyAdd::Failed { detail },
        }
    }

    /// What a delete reports.
    pub(crate) fn delete(self) -> KeyDelete {
        match self {
            Self::NoSession => KeyDelete::NoSession,
            Self::Locked => KeyDelete::Locked,
            Self::Denied => KeyDelete::Denied,
            Self::TimedOut => KeyDelete::Failed {
                detail: no_answer(),
            },
            Self::Gone => KeyDelete::NotFound,
            Self::Failed { detail } => KeyDelete::Failed { detail },
        }
    }
}
