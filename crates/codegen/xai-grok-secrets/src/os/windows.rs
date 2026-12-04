//! The key item in Windows Credential Manager: a `CRED_TYPE_GENERIC` credential persisted for the
//! local machine (no roaming copy). Any process of the same user can read it.

use std::ffi::c_void;

use ::windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_NO_SUCH_LOGON_SESSION, ERROR_NOT_FOUND, ERROR_TIMEOUT, WIN32_ERROR,
};
use ::windows::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};
use ::windows::core::{PCWSTR, PWSTR};
use zeroize::Zeroizing;

use super::{DataKey, KEY_SERVICE, KeyAdd, KeyDelete, KeyRead, OsKeyStore, Protection};

pub(crate) struct WindowsKeyStore;

/// `mlx-agent:<account>`, NUL-terminated UTF-16.
fn target_name(account: &str) -> Vec<u16> {
    wide(&format!("{KEY_SERVICE}:{account}"))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A failed call's state. `ERROR_NO_SUCH_LOGON_SESSION` is a logon with no credential set (a
/// service or network logon): the store exists for the user but not for this session.
fn failure(error: &::windows::core::Error) -> KeyRead {
    match WIN32_ERROR::from_error(error) {
        Some(ERROR_NOT_FOUND) => KeyRead::NotFound,
        Some(ERROR_NO_SUCH_LOGON_SESSION) => KeyRead::Locked,
        Some(ERROR_ACCESS_DENIED) => KeyRead::Denied,
        Some(ERROR_TIMEOUT) => KeyRead::TimedOut,
        _ => KeyRead::Failed {
            detail: format!("{error}"),
        },
    }
}

impl OsKeyStore for WindowsKeyStore {
    fn read(&self, account: &str) -> KeyRead {
        let target = target_name(account);
        let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `target` is NUL-terminated and outlives the call; on success `credential` points
        // to a block that must be released with `CredFree`.
        let read = unsafe {
            CredReadW(
                PCWSTR(target.as_ptr()),
                CRED_TYPE_GENERIC,
                None,
                &mut credential,
            )
        };
        if let Err(error) = read {
            return failure(&error);
        }
        if credential.is_null() {
            return KeyRead::Failed {
                detail: "CredReadW returned no credential".to_owned(),
            };
        }
        // SAFETY: `credential` is the valid block returned above; its blob pointer covers
        // `CredentialBlobSize` bytes. The blob is wiped before the block is freed.
        unsafe {
            let size = (*credential).CredentialBlobSize as usize;
            let blob = (*credential).CredentialBlob;
            let state = if blob.is_null() || size != 32 {
                KeyRead::Failed {
                    detail: format!("the key item holds {size} bytes, not 32"),
                }
            } else {
                let mut bytes = [0u8; 32];
                std::ptr::copy_nonoverlapping(blob, bytes.as_mut_ptr(), 32);
                let key = DataKey::new(bytes);
                zeroize::Zeroize::zeroize(&mut bytes);
                KeyRead::Found(key)
            };
            if !blob.is_null() {
                std::ptr::write_bytes(blob, 0, size);
            }
            CredFree(credential as *const c_void);
            state
        }
    }

    /// `CredWriteW` has no create-only mode: it replaces an existing credential. The item is
    /// checked first, and the agent home's store lock, which every writer of this account takes,
    /// is held until this call returns (also when the caller stopped waiting), so the check and
    /// the write cannot interleave with another writer.
    fn add(&self, account: &str, key: &DataKey) -> KeyAdd {
        match self.read(account) {
            KeyRead::NotFound => {}
            KeyRead::Found(_) => return KeyAdd::Duplicate,
            KeyRead::Locked => return KeyAdd::Locked,
            KeyRead::Denied => return KeyAdd::Denied,
            KeyRead::TimedOut => {
                return KeyAdd::Failed {
                    detail: "Credential Manager timed out".to_owned(),
                };
            }
            KeyRead::Failed { detail } => return KeyAdd::Failed { detail },
        }
        let mut target = target_name(account);
        let mut user = wide(account);
        let mut blob = Zeroizing::new(*key.as_bytes());
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target.as_mut_ptr()),
            UserName: PWSTR(user.as_mut_ptr()),
            CredentialBlobSize: 32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // SAFETY: every pointer in `credential` points into a buffer that outlives the call.
        match unsafe { CredWriteW(&credential, 0) } {
            Ok(()) => KeyAdd::Added,
            Err(error) => match failure(&error) {
                KeyRead::Locked => KeyAdd::Locked,
                KeyRead::Denied => KeyAdd::Denied,
                _ => KeyAdd::Failed {
                    detail: format!("{error}"),
                },
            },
        }
    }

    fn delete(&self, account: &str) -> KeyDelete {
        let target = target_name(account);
        // SAFETY: `target` is NUL-terminated and outlives the call.
        match unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) } {
            Ok(()) => KeyDelete::Deleted,
            Err(error) => match failure(&error) {
                KeyRead::NotFound => KeyDelete::NotFound,
                KeyRead::Locked => KeyDelete::Locked,
                KeyRead::Denied => KeyDelete::Denied,
                _ => KeyDelete::Failed {
                    detail: format!("{error}"),
                },
            },
        }
    }

    fn protection(&self) -> Protection {
        Protection::UserReadable
    }
}
