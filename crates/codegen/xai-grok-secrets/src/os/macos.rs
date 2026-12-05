//! The key item in the file-based macOS keychain, through raw `SecItemAdd` / `SecItemCopyMatching`.
//!
//! The data-protection keychain needs a provisioning profile, which a bare binary cannot carry, so
//! the item lives in the login keychain. Its default access list trusts the binary that created
//! it; any other binary gets a prompt. `set_generic_password` is not used because it overwrites an
//! existing item, and replacing the key would make `credentials.enc` unreadable.

use std::ptr;

use core_foundation::array::CFArray;
use core_foundation::base::{CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::data::CFData;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::{CFString, CFStringRef};
use security_framework::base::Error as SecError;
use security_framework::os::macos::keychain::SecKeychain;
use security_framework_sys::base::{
    errSecAuthFailed, errSecDuplicateItem, errSecItemNotFound, errSecSuccess,
};
use security_framework_sys::item::{
    kSecAttrAccount, kSecAttrLabel, kSecAttrService, kSecAttrSynchronizable, kSecClass,
    kSecClassGenericPassword, kSecMatchSearchList, kSecReturnData, kSecUseKeychain, kSecValueData,
};
use security_framework_sys::keychain_item::{SecItemAdd, SecItemCopyMatching, SecItemDelete};

use super::{DataKey, KEY_SERVICE, KeyAdd, KeyDelete, KeyRead, OsKeyStore, Protection};

#[cfg(test)]
#[path = "macos_tests.rs"]
mod tests;

const ERR_SEC_SUCCESS: i32 = errSecSuccess;
const ERR_SEC_ITEM_NOT_FOUND: i32 = errSecItemNotFound;
const ERR_SEC_DUPLICATE_ITEM: i32 = errSecDuplicateItem;
/// The user refused access in the prompt, or the keychain refused this binary.
const ERR_SEC_AUTH_FAILED: i32 = errSecAuthFailed;
/// The keychain is locked and no UI may be shown to unlock it (SSH session, no GUI login).
const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;
/// The user dismissed the unlock or access prompt.
const ERR_SEC_USER_CANCELED: i32 = -128;

const LABEL: &str = "mlx-agent credentials key";

pub(crate) struct MacKeyStore {
    /// Only this keychain file instead of the user's search list and default keychain.
    keychain: Option<SecKeychain>,
}

impl MacKeyStore {
    /// Reads search the user's keychain list; the item is added to the default (login) keychain.
    pub(crate) fn login() -> Self {
        Self { keychain: None }
    }

    /// Reads and adds only in the keychain file at `path`.
    #[cfg(test)]
    pub(crate) fn in_keychain_file(path: &std::path::Path) -> Result<Self, SecError> {
        Ok(Self {
            keychain: Some(SecKeychain::open(path)?),
        })
    }

    fn attributes(&self, account: &str, purpose: Purpose) -> Vec<(CFString, CFType)> {
        let key = |name: CFStringRef| unsafe { CFString::wrap_under_get_rule(name) };
        let mut attributes = vec![
            (key(unsafe { kSecClass }), unsafe {
                CFString::wrap_under_get_rule(kSecClassGenericPassword).into_CFType()
            }),
            (
                key(unsafe { kSecAttrService }),
                CFString::new(KEY_SERVICE).into_CFType(),
            ),
            (
                key(unsafe { kSecAttrAccount }),
                CFString::new(account).into_CFType(),
            ),
            (
                key(unsafe { kSecAttrSynchronizable }),
                CFBoolean::false_value().into_CFType(),
            ),
        ];
        if let Some(keychain) = &self.keychain {
            attributes.push(match purpose {
                Purpose::Read => (
                    key(unsafe { kSecMatchSearchList }),
                    CFArray::from_CFTypes(std::slice::from_ref(keychain)).into_CFType(),
                ),
                Purpose::Add => (key(unsafe { kSecUseKeychain }), keychain.as_CFType()),
            });
        }
        attributes
    }
}

#[derive(Clone, Copy)]
enum Purpose {
    Read,
    Add,
}

impl OsKeyStore for MacKeyStore {
    fn read(&self, account: &str) -> KeyRead {
        let mut query = self.attributes(account, Purpose::Read);
        query.push((
            unsafe { CFString::wrap_under_get_rule(kSecReturnData) },
            CFBoolean::true_value().into_CFType(),
        ));
        let query = CFDictionary::from_CFType_pairs(&query);
        let mut result: CFTypeRef = ptr::null();
        // SAFETY: `query` is a valid dictionary for the call; `result` is an out pointer that the
        // call fills with a +1 reference on success.
        let status = unsafe { SecItemCopyMatching(query.as_concrete_TypeRef(), &mut result) };
        match status {
            ERR_SEC_SUCCESS if !result.is_null() => {
                // SAFETY: a successful copy returns an owned reference.
                let value = unsafe { CFType::wrap_under_create_rule(result) };
                match value.downcast_into::<CFData>() {
                    Some(data) => match <[u8; 32]>::try_from(data.bytes()) {
                        Ok(bytes) => KeyRead::Found(DataKey::new(bytes)),
                        Err(_) => KeyRead::Failed {
                            detail: format!(
                                "the key item holds {} bytes, not 32",
                                data.bytes().len()
                            ),
                        },
                    },
                    None => KeyRead::Failed {
                        detail: "the key item returned no data".to_owned(),
                    },
                }
            }
            ERR_SEC_SUCCESS => KeyRead::Failed {
                detail: "the key item returned no data".to_owned(),
            },
            ERR_SEC_ITEM_NOT_FOUND => KeyRead::NotFound,
            ERR_SEC_INTERACTION_NOT_ALLOWED => KeyRead::Locked,
            ERR_SEC_AUTH_FAILED | ERR_SEC_USER_CANCELED => KeyRead::Denied,
            other => KeyRead::Failed {
                detail: describe(other),
            },
        }
    }

    fn add(&self, account: &str, key: &DataKey) -> KeyAdd {
        let mut attributes = self.attributes(account, Purpose::Add);
        attributes.push((
            unsafe { CFString::wrap_under_get_rule(kSecAttrLabel) },
            CFString::new(LABEL).into_CFType(),
        ));
        attributes.push((
            unsafe { CFString::wrap_under_get_rule(kSecValueData) },
            CFData::from_buffer(key.as_bytes()).into_CFType(),
        ));
        let attributes = CFDictionary::from_CFType_pairs(&attributes);
        // SAFETY: `attributes` is a valid dictionary; a null result pointer asks for no result.
        let status = unsafe { SecItemAdd(attributes.as_concrete_TypeRef(), ptr::null_mut()) };
        match status {
            ERR_SEC_SUCCESS => KeyAdd::Added,
            ERR_SEC_DUPLICATE_ITEM => KeyAdd::Duplicate,
            ERR_SEC_INTERACTION_NOT_ALLOWED => KeyAdd::Locked,
            ERR_SEC_AUTH_FAILED | ERR_SEC_USER_CANCELED => KeyAdd::Denied,
            other => KeyAdd::Failed {
                detail: describe(other),
            },
        }
    }

    fn delete(&self, account: &str) -> KeyDelete {
        let query = CFDictionary::from_CFType_pairs(&self.attributes(account, Purpose::Read));
        // SAFETY: `query` is a valid dictionary for the call.
        let status = unsafe { SecItemDelete(query.as_concrete_TypeRef()) };
        match status {
            ERR_SEC_SUCCESS => KeyDelete::Deleted,
            ERR_SEC_ITEM_NOT_FOUND => KeyDelete::NotFound,
            ERR_SEC_INTERACTION_NOT_ALLOWED => KeyDelete::Locked,
            ERR_SEC_AUTH_FAILED | ERR_SEC_USER_CANCELED => KeyDelete::Denied,
            other => KeyDelete::Failed {
                detail: describe(other),
            },
        }
    }

    fn protection(&self) -> Protection {
        Protection::Acl
    }
}

fn describe(status: i32) -> String {
    match SecError::from_code(status).message() {
        Some(message) => format!("OSStatus {status}: {message}"),
        None => format!("OSStatus {status}"),
    }
}
