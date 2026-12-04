//! Secret env and header values: new refs and their stored values.

use std::time::{SystemTime, UNIX_EPOCH};

use ring::rand::{SecureRandom, SystemRandom};
use xai_grok_config::mcp_servers::{SecretRef, SecretRefKind};
use zeroize::Zeroizing;

use crate::model::{Credentials, StoredValue};

#[cfg(test)]
#[path = "values_tests.rs"]
mod tests;

/// A fresh ref for `server`'s `kind` value `name`. `None` when the server or value name holds a
/// character a ref cannot (anything but ASCII letters, digits, `-` and `_`), or the system random
/// source failed.
pub fn new_ref(server: &str, kind: SecretRefKind, name: &str) -> Option<SecretRef> {
    let mut nonce = [0u8; 4];
    SystemRandom::new().fill(&mut nonce).ok()?;
    SecretRef::new(server, kind, name, u32::from_le_bytes(nonce))
}

/// What a stored value is bound to; a ref resolves only where all three match.
#[derive(Clone, Copy, Debug)]
pub struct ValueBinding<'a> {
    /// `user`, `project:<root>` or `plugin:<id>`.
    pub origin: &'a str,
    /// The MCP server name.
    pub server: &'a str,
    /// Where the value is sent: scheme+host+port, or a hash of command and args.
    pub dest: &'a str,
}

impl Credentials {
    /// Store `value` under `secret_ref`'s id, bound to `binding`. `false`, and nothing changes,
    /// when the id is taken.
    pub fn insert_value(
        &mut self,
        secret_ref: &SecretRef,
        value: Zeroizing<String>,
        binding: ValueBinding<'_>,
    ) -> bool {
        let id = secret_ref.id();
        if self.values.contains_key(&id) {
            return false;
        }
        let created_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        self.values.insert(
            id,
            StoredValue {
                value,
                origin: binding.origin.to_owned(),
                server: binding.server.to_owned(),
                dest: binding.dest.to_owned(),
                created_at,
            },
        );
        true
    }

    /// Whether the value `secret_ref` names is stored and bound to `binding`.
    pub fn value_is_bound(&self, secret_ref: &SecretRef, binding: ValueBinding<'_>) -> bool {
        self.values.get(&secret_ref.id()).is_some_and(|value| {
            value.origin == binding.origin
                && value.server == binding.server
                && value.dest == binding.dest
        })
    }

    /// Drop the values with these ids; returns how many were stored.
    pub fn remove_values<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>) -> usize {
        ids.into_iter()
            .filter(|id| self.values.remove(*id).is_some())
            .count()
    }

    /// Drop the values with these ids that are bound to `origin`; a value of another origin
    /// stays, even when a copied ref names it. Returns how many were removed.
    pub fn remove_values_of_origin<'a>(
        &mut self,
        ids: impl IntoIterator<Item = &'a str>,
        origin: &str,
    ) -> usize {
        let mut removed = 0;
        for id in ids {
            if self
                .values
                .get(id)
                .is_some_and(|value| value.origin == origin)
            {
                self.values.remove(id);
                removed += 1;
            }
        }
        removed
    }
}
