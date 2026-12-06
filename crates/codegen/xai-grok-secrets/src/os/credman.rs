//! What a failed Credential Manager call (`CredReadW`, `CredWriteW`, `CredDeleteW`) means for the
//! key item. Plain codes, so the mapping is tested on every platform.

use super::{KeyAdd, KeyDelete, KeyRead};

#[cfg(test)]
#[path = "credman_tests.rs"]
mod tests;

pub(crate) const ERROR_ACCESS_DENIED: u32 = 5;
pub(crate) const ERROR_NOT_FOUND: u32 = 1168;
pub(crate) const ERROR_NO_SUCH_LOGON_SESSION: u32 = 1312;
pub(crate) const ERROR_TIMEOUT: u32 = 1460;

/// The state behind a failed call's Win32 code. `detail` is the OS message, used when the code
/// means nothing more specific.
pub(crate) fn failure(code: Option<u32>, detail: String) -> KeyRead {
    match code {
        Some(ERROR_NOT_FOUND) => KeyRead::NotFound,
        // A logon with no credential set (a service, or an OpenSSH key logon): the store exists
        // for the user but not for this session. Nothing there is locked.
        Some(ERROR_NO_SUCH_LOGON_SESSION) => KeyRead::NoSession,
        Some(ERROR_ACCESS_DENIED) => KeyRead::Denied,
        Some(ERROR_TIMEOUT) => KeyRead::TimedOut,
        _ => KeyRead::Failed { detail },
    }
}

/// A failed `CredWriteW`.
pub(crate) fn add_failure(code: Option<u32>, detail: String) -> KeyAdd {
    match failure(code, detail.clone()) {
        KeyRead::NoSession => KeyAdd::NoSession,
        KeyRead::Denied => KeyAdd::Denied,
        _ => KeyAdd::Failed { detail },
    }
}

/// A failed `CredDeleteW`.
pub(crate) fn delete_failure(code: Option<u32>, detail: String) -> KeyDelete {
    match failure(code, detail.clone()) {
        KeyRead::NotFound => KeyDelete::NotFound,
        KeyRead::NoSession => KeyDelete::NoSession,
        KeyRead::Denied => KeyDelete::Denied,
        _ => KeyDelete::Failed { detail },
    }
}
