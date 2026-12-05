//! The stored document. Secret text lives only in `Zeroizing` buffers, and no `Debug` output shows it.

use std::collections::BTreeMap;
use std::fmt;
use std::io;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;
use zeroize::Zeroizing;

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;

/// Everything the store holds: `{ "oauth": { "<server>:<url>": <json> }, "values": { "<id>": {...} } }`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    /// OAuth state per `"<server>:<url>"`, kept as the JSON the OAuth client writes.
    #[serde(default)]
    pub oauth: BTreeMap<String, OAuthEntry>,
    /// Secret env and header values per ref id.
    #[serde(default)]
    pub values: BTreeMap<String, StoredValue>,
}

impl Credentials {
    pub fn is_empty(&self) -> bool {
        self.oauth.is_empty() && self.values.is_empty()
    }

    /// Take in the entries of `other`, a store being retired. Where both hold one OAuth entry, the
    /// newer `token_received_at` wins (an entry with none is older than one with any): a stale copy
    /// would bring back a spent refresh token. Values keep their ids; where both hold one id, the
    /// newer `created_at` wins. Ties keep the entry already here.
    pub(crate) fn absorb(&mut self, other: Credentials) {
        for (key, incoming) in other.oauth {
            match self.oauth.get(&key) {
                Some(current) if incoming.token_received_at() <= current.token_received_at() => {}
                _ => {
                    self.oauth.insert(key, incoming);
                }
            }
        }
        for (id, incoming) in other.values {
            match self.values.get(&id) {
                Some(current) if incoming.created_at <= current.created_at => {}
                _ => {
                    self.values.insert(id, incoming);
                }
            }
        }
    }

    /// The document as JSON in a buffer that is wiped on drop.
    pub(crate) fn to_json(&self) -> serde_json::Result<Zeroizing<Vec<u8>>> {
        to_json_exact(self)
    }

    /// Parse a document. The error names the position and kind only: serde's own text can quote
    /// the offending value, which may be a secret.
    pub(crate) fn from_json(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes).map_err(|e| {
            format!(
                "{} at line {} column {}",
                match e.classify() {
                    serde_json::error::Category::Io => "read error",
                    serde_json::error::Category::Syntax => "invalid JSON",
                    serde_json::error::Category::Data => "unexpected shape",
                    serde_json::error::Category::Eof => "truncated JSON",
                },
                e.line(),
                e.column()
            )
        })
    }
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("oauth", &self.oauth.keys().collect::<Vec<_>>())
            .field("values", &self.values)
            .finish()
    }
}

/// One OAuth entry as JSON text.
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthEntry(Zeroizing<String>);

impl OAuthEntry {
    /// Serialize `value` (rmcp's `StoredCredentials`) into an entry.
    pub fn from_value<T: Serialize>(value: &T) -> serde_json::Result<Self> {
        let mut bytes = to_json_exact(value)?;
        let text = String::from_utf8(std::mem::take(&mut *bytes)).map_err(|e| {
            drop(Zeroizing::new(e.into_bytes()));
            <serde_json::Error as serde::ser::Error>::custom("serializer produced invalid UTF-8")
        })?;
        Ok(Self(Zeroizing::new(text)))
    }

    /// Deserialize the entry back into the caller's type.
    pub fn to_value<T: DeserializeOwned>(&self) -> serde_json::Result<T> {
        serde_json::from_str(&self.0)
    }

    /// The raw JSON text.
    pub fn json(&self) -> &str {
        &self.0
    }

    /// The OAuth client's `token_received_at` (unix seconds), if the entry has a numeric one.
    fn token_received_at(&self) -> Option<u64> {
        #[derive(Deserialize)]
        struct Stamp {
            #[serde(default)]
            token_received_at: Option<u64>,
        }
        serde_json::from_str::<Stamp>(&self.0)
            .ok()
            .and_then(|stamp| stamp.token_received_at)
    }
}

impl fmt::Debug for OAuthEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OAuthEntry(<redacted>)")
    }
}

impl Serialize for OAuthEntry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let raw: &RawValue = serde_json::from_str(&self.0).map_err(serde::ser::Error::custom)?;
        raw.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for OAuthEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        Ok(Self(Zeroizing::new(String::from(Box::<str>::from(raw)))))
    }
}

/// A secret MCP value or model API key, and what it is bound to.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredValue {
    pub value: Zeroizing<String>,
    /// Where the config that refers to it came from: `user`, `project:<root>` or `plugin:<id>`.
    pub origin: String,
    /// The MCP server name, or for a model key the table that holds it (`model.<key>` /
    /// `model_providers.<id>`).
    pub server: String,
    /// Fingerprint of where the value is sent: scheme+host+port, or a hash of command and args.
    pub dest: String,
    /// Unix seconds.
    pub created_at: u64,
}

impl fmt::Debug for StoredValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredValue")
            .field("value", &"<redacted>")
            .field("origin", &self.origin)
            .field("server", &self.server)
            .field("dest", &self.dest)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// Serialize into a buffer sized up front, so no grown-and-freed copy of the secret stays behind.
fn to_json_exact<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<Zeroizing<Vec<u8>>> {
    let mut counter = ByteCounter(0);
    serde_json::to_writer(&mut counter, value)?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(counter.0));
    serde_json::to_writer(&mut *bytes, value)?;
    Ok(bytes)
}

struct ByteCounter(usize);

impl io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
