//! `secret:` refs in the `api_key` of a model provider or a model in the user `config.toml`.
//!
//! ```text
//! [model_providers.gw]   api_key = "secret:model_providers.gw.api_key.1a2b3c4d"
//! [model."gpt-5.1"]      api_key = "secret:model.gpt-5_1.api_key.0f9e8d7c"
//! store id               model_providers.gw.api_key.1a2b3c4d
//! store value            { value, origin: "user", server: "model_providers.gw", dest: "url:https://host:443" }
//! ```
//!
//! The label in a ref is the table's id with every character a ref cannot hold replaced by `_`;
//! it is there to be read. A stored value is bound to the exact table (`server`), so two tables
//! whose labels match never share a value.

use std::fmt;
use std::path::Path;

use crate::mcp_servers::ConfiguredValue;
use crate::secret_refs::{SECRET_PREFIX, StoredRef, is_nonce, is_ref_word, is_secret_text};

const FIELD: &str = "api_key";

/// Which table of `config.toml` holds an `api_key`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ModelKeyTable {
    /// `[model_providers.<id>]`
    Provider,
    /// `[model.<key>]`
    Model,
}

impl ModelKeyTable {
    /// The table's name in `config.toml`, and the first segment of its refs.
    pub fn as_str(self) -> &'static str {
        match self {
            ModelKeyTable::Provider => "model_providers",
            ModelKeyTable::Model => "model",
        }
    }

    fn parse(segment: &str) -> Option<ModelKeyTable> {
        match segment {
            "model_providers" => Some(ModelKeyTable::Provider),
            "model" => Some(ModelKeyTable::Model),
            _ => None,
        }
    }
}

/// One `api_key` field: the table and the id of the entry that holds it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ModelKeySlot {
    table: ModelKeyTable,
    id: String,
}

impl ModelKeySlot {
    /// `[model_providers.<id>] api_key`.
    pub fn provider(id: impl Into<String>) -> ModelKeySlot {
        ModelKeySlot {
            table: ModelKeyTable::Provider,
            id: id.into(),
        }
    }

    /// `[model.<key>] api_key`.
    pub fn model(key: impl Into<String>) -> ModelKeySlot {
        ModelKeySlot {
            table: ModelKeyTable::Model,
            id: key.into(),
        }
    }

    pub fn table(&self) -> ModelKeyTable {
        self.table
    }

    /// The provider id or model key, exactly as `config.toml` has it.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// What a stored value is bound to: `model_providers.<id>` or `model.<key>`, with the exact id.
    pub fn owner(&self) -> String {
        format!("{}.{}", self.table.as_str(), self.id)
    }

    /// The id as a ref holds it: each character other than ASCII letters, digits, `-` and `_`
    /// becomes `_` (`gpt-5.1` → `gpt-5_1`); an empty id is `_`.
    pub fn label(&self) -> String {
        if self.id.is_empty() {
            return "_".to_owned();
        }
        self.id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    }

    /// The table header as `config.toml` writes it: `[model_providers.gw]`, `[model."gpt-5.1"]`.
    pub fn display(&self) -> String {
        format!(
            "[{}.{}]",
            self.table.as_str(),
            toml_edit::Key::new(self.id.as_str()).display_repr()
        )
    }

    /// The `mlx agent secrets` option that names this slot: `--provider gw`, `--model gpt-5.1`.
    pub fn cli_flag(&self) -> String {
        let flag = match self.table {
            ModelKeyTable::Provider => "--provider",
            ModelKeyTable::Model => "--model",
        };
        let shell_safe = !self.id.is_empty()
            && self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/'));
        if shell_safe {
            format!("{flag} {}", self.id)
        } else {
            format!("{flag} '{}'", self.id.replace('\'', r"'\''"))
        }
    }
}

/// A parsed `secret:<table>.<label>.api_key.<8 hex>` ref.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelKeyRef {
    table: ModelKeyTable,
    label: String,
    nonce: String,
}

impl ModelKeyRef {
    /// The ref `value` is, if the whole value is one. No trimming.
    pub fn parse(value: &str) -> Option<ModelKeyRef> {
        let mut segments = value.strip_prefix(SECRET_PREFIX)?.split('.');
        let table = ModelKeyTable::parse(segments.next()?)?;
        let label = segments.next().filter(|s| is_ref_word(s))?;
        if segments.next()? != FIELD {
            return None;
        }
        let nonce = segments.next().filter(|s| is_nonce(s))?;
        if segments.next().is_some() {
            return None;
        }
        Some(ModelKeyRef {
            table,
            label: label.to_owned(),
            nonce: nonce.to_owned(),
        })
    }

    /// A ref for `slot`, with `nonce` as its 8 hex digits.
    pub fn new(slot: &ModelKeySlot, nonce: u32) -> ModelKeyRef {
        ModelKeyRef {
            table: slot.table,
            label: slot.label(),
            nonce: format!("{nonce:08x}"),
        }
    }

    /// Whether this ref was made for `slot`: its table and label. A ref copied into another
    /// table does not name it.
    pub fn names(&self, slot: &ModelKeySlot) -> bool {
        self.table == slot.table && self.label == slot.label()
    }

    pub fn table(&self) -> ModelKeyTable {
        self.table
    }

    /// The key of the value in the credential store: the ref without `secret:`.
    pub fn id(&self) -> String {
        format!(
            "{}.{}.{FIELD}.{}",
            self.table.as_str(),
            self.label,
            self.nonce
        )
    }
}

impl fmt::Display for ModelKeyRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{SECRET_PREFIX}{}", self.id())
    }
}

impl StoredRef for ModelKeyRef {
    fn id(&self) -> String {
        ModelKeyRef::id(self)
    }
}

/// The `api_key` of `slot` as `path` has it written: read as TOML text, with no `${VAR}`
/// expansion and no other config layer. `None` when the file, the table or a string `api_key` is
/// not there.
pub fn written_api_key(path: &Path, slot: &ModelKeySlot) -> Option<String> {
    read_toml(path)?
        .get(slot.table.as_str())?
        .get(slot.id.as_str())?
        .get(FIELD)?
        .as_str()
        .map(str::to_owned)
}

/// Every string `api_key` of `[model_providers.*]` and `[model.*]` in `path`, as written.
pub fn written_api_keys(path: &Path) -> Vec<(ModelKeySlot, String)> {
    let Some(root) = read_toml(path) else {
        return Vec::new();
    };
    [ModelKeyTable::Provider, ModelKeyTable::Model]
        .into_iter()
        .filter_map(|table| Some((table, root.get(table.as_str())?.as_table()?)))
        .flat_map(|(table, entries)| {
            entries.iter().filter_map(move |(id, entry)| {
                let value = entry.get(FIELD)?.as_str()?;
                Some((
                    ModelKeySlot {
                        table,
                        id: id.clone(),
                    },
                    value.to_owned(),
                ))
            })
        })
        .collect()
}

fn read_toml(path: &Path) -> Option<toml::Value> {
    let text = std::fs::read_to_string(path).ok()?;
    crate::toml_de::parse_value(&text).ok()
}

/// Whether a written `api_key` puts a key on disk as text: a literal, or a `${VAR:-text}` fallback
/// (the same rule as MCP values). A `secret:` value, `${VAR}`, and a blank value (no key at all)
/// do not.
pub fn api_key_is_plaintext(value: &str) -> bool {
    !value.trim().is_empty()
        && !is_secret_text(value)
        && ConfiguredValue::describe(FIELD, value).plaintext
}

/// How many `api_key` values of `path` are written as text (see [`api_key_is_plaintext`]).
pub fn plaintext_api_keys(path: &Path) -> usize {
    written_api_keys(path)
        .iter()
        .filter(|(_, value)| api_key_is_plaintext(value))
        .count()
}

#[cfg(test)]
#[path = "model_keys_tests.rs"]
mod tests;
