//! Write the `api_key` of a model provider or a model in the user `config.toml` as a stored ref,
//! remove it, and move the keys written there as text into the credential store.
//!
//! ```text
//! config lock ─► read config.toml ─► the table, as written ─► host of its effective base_url
//!   ─► store: each key in, under a new ref bound to {user, table, host}
//!   ─► publish config.toml (failed: the new keys out again)
//!   ─► the replaced ref's key out, when this table owned it
//! ```
//!
//! The file is written only after the store holds the new keys, so a crash in between leaves the
//! old `api_key` in place and an unused key in the store.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use toml_edit::{DocumentMut, Item, TableLike};
use xai_grok_config::mcp_servers::{
    ValueClass, http_secret_dest, literal_value, variable_set_here,
};
use xai_grok_config::model_keys::{ModelKeyRef, ModelKeySlot, ModelKeyTable, api_key_is_plaintext};
use xai_grok_config::secret_refs::is_secret_text;
use xai_grok_secrets::{CredentialStore, SecretsError, ValueBinding, Zeroizing, new_model_key_ref};

use crate::agent::model_keys::{USER_ORIGIN, shown_dest};

#[cfg(test)]
#[path = "model_keys_tests.rs"]
mod tests;

const FIELD: &str = "api_key";

/// Why an `api_key` was not written or moved. Holds no key.
#[derive(Debug, thiserror::Error)]
pub enum ModelKeyWriteError {
    #[error("add {table} to {path} first")]
    NoTable { table: String, path: String },
    #[error("{table}: {}", .reason.describe())]
    Unbindable { table: String, reason: ModelKeySkip },
    #[error("a new secret id is already taken; try again")]
    IdTaken,
    #[error("{0}")]
    Store(#[from] SecretsError),
    #[error(transparent)]
    Config(anyhow::Error),
}

/// Why a key stays where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelKeySkip {
    /// `${VAR:-text}`: a stored key is not expanded, so moving it would change the key sent.
    EnvFallback,
    /// The value names a variable set where the command runs: the stored key would differ from
    /// the key sent.
    NamesSetVariable,
    /// The table's effective `base_url` has no host.
    NoHost,
    /// The agent does not load the table: a model missing from its list, or a provider it
    /// rejected.
    NotLoaded,
}

impl ModelKeySkip {
    pub fn describe(self) -> &'static str {
        match self {
            ModelKeySkip::EnvFallback => {
                "the value has a ${VAR:-text} fallback; move the fallback text out first"
            }
            ModelKeySkip::NamesSetVariable => {
                "the value names an environment variable that is set here, so the stored key \
                 would differ from the key sent; write each $ that belongs to the key as $$"
            }
            ModelKeySkip::NoHost => "its base_url has no host to bind the key to",
            ModelKeySkip::NotLoaded => {
                "the agent does not load this table, so it has no base_url to bind the key to"
            }
        }
    }
}

/// What an `api_key` field held. Never the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiKeyKind {
    /// A key written as text, also as the fallback of `${VAR:-text}`.
    Text,
    /// Made only of variables (`${VAR}`).
    Variable,
    /// Empty, or only spaces.
    Empty,
    /// A ref to the key this table stored.
    StoredKey,
    /// A `secret:` value that is not a ref of this table.
    OtherSecret,
    NotAString,
}

impl ApiKeyKind {
    fn of(item: &Item, slot: &ModelKeySlot) -> (ApiKeyKind, Option<ModelKeyRef>) {
        let Some(text) = item.as_str() else {
            return (ApiKeyKind::NotAString, None);
        };
        if text.trim().is_empty() {
            (ApiKeyKind::Empty, None)
        } else if is_secret_text(text) {
            match ModelKeyRef::parse(text).filter(|key_ref| key_ref.names(slot)) {
                Some(key_ref) => (ApiKeyKind::StoredKey, Some(key_ref)),
                None => (ApiKeyKind::OtherSecret, None),
            }
        } else if api_key_is_plaintext(text) {
            (ApiKeyKind::Text, None)
        } else {
            (ApiKeyKind::Variable, None)
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            ApiKeyKind::Text => "a key written as text",
            ApiKeyKind::Variable => "a variable reference",
            ApiKeyKind::Empty => "an empty value",
            ApiKeyKind::StoredKey => "a stored key ref",
            ApiKeyKind::OtherSecret => "a secret: value that is not this table's ref",
            ApiKeyKind::NotAString => "a value that is not a string",
        }
    }
}

/// What [`set_model_api_key`] did. Holds the ref, never the key.
#[derive(Debug)]
pub struct ModelKeySet {
    pub path: PathBuf,
    pub key_ref: ModelKeyRef,
    /// `scheme://host:port`, the only place the key is sent.
    pub bound_to: String,
    pub replaced: Option<ApiKeyKind>,
    /// The table's other credential fields, which `api_key` comes before.
    pub shadowed: Vec<&'static str>,
    /// `Some` when the replaced `api_key` was a ref of this table: whether the store held its
    /// key and deleted it.
    pub old_key_deleted: Option<Result<bool, SecretsError>>,
}

/// What [`remove_model_api_key`] did.
#[derive(Debug)]
pub struct ModelKeyRemoved {
    pub path: PathBuf,
    /// `None`: the table had no `api_key`, and nothing changed.
    pub removed: Option<ApiKeyKind>,
    /// `Some` when the removed `api_key` was a ref of this table: whether the store held its key
    /// and deleted it.
    pub stored_key_deleted: Option<Result<bool, SecretsError>>,
}

/// What [`migrate_model_keys`] did to the user `config.toml`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ModelKeysMigration {
    pub path: PathBuf,
    /// Tables whose `api_key` is now a stored key, with the `scheme://host:port` it is sent to.
    pub moved: Vec<(ModelKeySlot, String)>,
    /// Keys still written as text.
    pub skipped: Vec<(ModelKeySlot, ModelKeySkip)>,
}

/// Store `key` as the `api_key` of `slot`, which the user `config.toml` must already have, bound
/// to the host of the table's effective `base_url`; the file gets a new ref in its place.
pub async fn set_model_api_key(
    slot: ModelKeySlot,
    key: Zeroizing<String>,
) -> Result<ModelKeySet, ModelKeyWriteError> {
    in_user_config(move |path, original, publish| set_text(path, original, &slot, key, publish))
        .await
}

/// Delete the `api_key` of `slot` from the user `config.toml`, whatever it holds, and the key a
/// stored ref of the table names.
pub async fn remove_model_api_key(
    slot: ModelKeySlot,
) -> Result<ModelKeyRemoved, ModelKeyWriteError> {
    in_user_config(move |path, original, publish| remove_text(path, original, &slot, publish)).await
}

/// Move each `api_key` the user `config.toml` holds as text into the credential store, as the
/// model gets it with no variable set (`$$` is one `$`). With nothing to move, the file is not
/// written and the store is not opened.
pub async fn migrate_model_keys() -> Result<ModelKeysMigration, ModelKeyWriteError> {
    in_user_config(migrate_text).await
}

type Publish<'a> = &'a dyn Fn(&str) -> std::io::Result<()>;

/// Runs `edit` on the user `config.toml` under the config lock, with `publish` writing the file.
async fn in_user_config<T: Send + 'static>(
    edit: impl FnOnce(&Path, &str, Publish<'_>) -> Result<T, ModelKeyWriteError> + Send + 'static,
) -> Result<T, ModelKeyWriteError> {
    let guard = super::persist::lock_config_writes()
        .await
        .map_err(|e| ModelKeyWriteError::Config(e.into()))?;
    guard
        .run_blocking(move |lock| {
            let path = super::user_config_path();
            let (dest, original) = super::persist::read_follow_bound(&path)
                .map_err(|e| config_error(format!("failed to read {}: {e}", path.display())))?;
            edit(&path, &original, &|text| {
                super::persist::atomic_write_follow_bound(lock, &path, &dest, text)
            })
        })
        .await
        .map_err(|e| config_error(format!("config write task failed: {e}")))?
}

fn set_text(
    path: &Path,
    original: &str,
    slot: &ModelKeySlot,
    key: Zeroizing<String>,
    publish: Publish<'_>,
) -> Result<ModelKeySet, ModelKeyWriteError> {
    let mut doc = parse(path, original)?;
    let table = table_mut(&mut doc, slot).ok_or_else(|| no_table(path, slot))?;
    let (replaced, old_ref) = match table.get(FIELD) {
        Some(item) => {
            let (kind, old_ref) = ApiKeyKind::of(item, slot);
            (Some(kind), old_ref)
        }
        None => (None, None),
    };
    let shadowed = shadowed_fields(table, slot);
    let dest = Destinations::load()?
        .of(slot)
        .map_err(|reason| ModelKeyWriteError::Unbindable {
            table: slot.display(),
            reason,
        })?;
    let key_ref = new_ref(slot)?;
    write_ref(table, &key_ref);
    let store = xai_grok_secrets::open_default()?;
    store_keys(
        &store,
        vec![(slot.clone(), key_ref.clone(), key, dest.clone())],
    )?;
    publish_or_take_out(&store, path, &doc.to_string(), &[key_ref.id()], publish)?;
    Ok(ModelKeySet {
        path: path.to_path_buf(),
        key_ref,
        bound_to: shown_dest(&dest).to_owned(),
        replaced,
        shadowed,
        old_key_deleted: old_ref.map(|old| drop_own_key(&store, slot, &old)),
    })
}

fn remove_text(
    path: &Path,
    original: &str,
    slot: &ModelKeySlot,
    publish: Publish<'_>,
) -> Result<ModelKeyRemoved, ModelKeyWriteError> {
    let mut doc = parse(path, original)?;
    let table = table_mut(&mut doc, slot).ok_or_else(|| no_table(path, slot))?;
    let Some(item) = table.remove(FIELD) else {
        return Ok(ModelKeyRemoved {
            path: path.to_path_buf(),
            removed: None,
            stored_key_deleted: None,
        });
    };
    let (kind, old_ref) = ApiKeyKind::of(&item, slot);
    publish(&doc.to_string())
        .map_err(|e| config_error(format!("failed to write {}: {e}", path.display())))?;
    let stored_key_deleted = old_ref.map(|old| {
        xai_grok_secrets::open_default().and_then(|store| drop_own_key(&store, slot, &old))
    });
    Ok(ModelKeyRemoved {
        path: path.to_path_buf(),
        removed: Some(kind),
        stored_key_deleted,
    })
}

fn migrate_text(
    path: &Path,
    original: &str,
    publish: Publish<'_>,
) -> Result<ModelKeysMigration, ModelKeyWriteError> {
    let mut report = ModelKeysMigration {
        path: path.to_path_buf(),
        ..ModelKeysMigration::default()
    };
    let mut doc = parse(path, original)?;
    let written = plaintext_keys(&doc);
    if written.is_empty() {
        return Ok(report);
    }
    let destinations = Destinations::load()?;
    let mut staged = Vec::new();
    for (slot, text) in written {
        let dest = if matches!(ValueClass::of(&text), ValueClass::EnvFallback { .. }) {
            Err(ModelKeySkip::EnvFallback)
        } else if variable_set_here(&text).is_some() {
            Err(ModelKeySkip::NamesSetVariable)
        } else {
            destinations.of(&slot)
        };
        match dest {
            Ok(dest) => {
                let key_ref = new_ref(&slot)?;
                if let Some(table) = table_mut(&mut doc, &slot) {
                    write_ref(table, &key_ref);
                }
                staged.push((slot, key_ref, Zeroizing::new(literal_value(&text)), dest));
            }
            Err(reason) => report.skipped.push((slot, reason)),
        }
    }
    if staged.is_empty() {
        return Ok(report);
    }
    let ids: Vec<String> = staged
        .iter()
        .map(|(_, key_ref, _, _)| key_ref.id())
        .collect();
    let moved: Vec<(ModelKeySlot, String)> = staged
        .iter()
        .map(|(slot, _, _, dest)| (slot.clone(), shown_dest(dest).to_owned()))
        .collect();
    let store = xai_grok_secrets::open_default()?;
    store_keys(&store, staged)?;
    publish_or_take_out(&store, path, &doc.to_string(), &ids, publish)?;
    report.moved = moved;
    Ok(report)
}

/// The `[model_providers.*]` and `[model.*]` tables whose `api_key` is written as text, with it.
fn plaintext_keys(doc: &DocumentMut) -> Vec<(ModelKeySlot, String)> {
    let mut written = Vec::new();
    for table in [ModelKeyTable::Provider, ModelKeyTable::Model] {
        let Some(entries) = doc.get(table.as_str()).and_then(Item::as_table_like) else {
            continue;
        };
        for (id, entry) in entries.iter() {
            let Some(text) = entry
                .as_table_like()
                .and_then(|entry| entry.get(FIELD))
                .and_then(Item::as_str)
            else {
                continue;
            };
            if api_key_is_plaintext(text) {
                let slot = match table {
                    ModelKeyTable::Provider => ModelKeySlot::provider(id),
                    ModelKeyTable::Model => ModelKeySlot::model(id),
                };
                written.push((slot, text.to_owned()));
            }
        }
    }
    written
}

/// The effective `base_url` of each table the agent loads.
struct Destinations {
    providers: IndexMap<String, Option<String>>,
    models: IndexMap<String, String>,
}

impl Destinations {
    fn load() -> Result<Destinations, ModelKeyWriteError> {
        let raw = crate::config::load_effective_config()
            .map_err(|e| config_error(format!("failed to read the agent config: {e}")))?;
        let config = crate::agent::config::Config::new_from_toml_cfg(&raw)
            .map_err(|e| config_error(format!("the agent config is not valid: {e}")))?;
        Ok(Destinations {
            providers: config
                .model_providers
                .iter()
                .map(|(id, provider)| (id.clone(), provider.base_url.clone()))
                .collect(),
            models: crate::agent::config::resolve_model_list(&config, None)
                .into_iter()
                .map(|(key, entry)| (key, entry.info.base_url))
                .collect(),
        })
    }

    /// The destination a key of `slot` is bound to, as the resolver checks it before each request.
    fn of(&self, slot: &ModelKeySlot) -> Result<String, ModelKeySkip> {
        let base_url = match slot.table() {
            ModelKeyTable::Provider => self
                .providers
                .get(slot.id())
                .ok_or(ModelKeySkip::NotLoaded)?
                .as_deref()
                .ok_or(ModelKeySkip::NoHost)?,
            ModelKeyTable::Model => self
                .models
                .get(slot.id())
                .map(String::as_str)
                .ok_or(ModelKeySkip::NotLoaded)?,
        };
        http_secret_dest(base_url).ok_or(ModelKeySkip::NoHost)
    }
}

fn parse(path: &Path, original: &str) -> Result<DocumentMut, ModelKeyWriteError> {
    xai_grok_config::toml_de::parse_document(original).map_err(|e| {
        config_error(format!(
            "refusing to rewrite unparseable {}: {e}; fix the syntax before retrying",
            path.display()
        ))
    })
}

fn table_mut<'d>(doc: &'d mut DocumentMut, slot: &ModelKeySlot) -> Option<&'d mut dyn TableLike> {
    doc.get_mut(slot.table().as_str())?
        .as_table_like_mut()?
        .get_mut(slot.id())?
        .as_table_like_mut()
}

fn no_table(path: &Path, slot: &ModelKeySlot) -> ModelKeyWriteError {
    ModelKeyWriteError::NoTable {
        table: slot.display(),
        path: path.display().to_string(),
    }
}

/// The credential fields of `slot`'s table that a set `api_key` comes before.
fn shadowed_fields(table: &dyn TableLike, slot: &ModelKeySlot) -> Vec<&'static str> {
    let fields: &[&'static str] = match slot.table() {
        ModelKeyTable::Provider => &["env_key", "auth_provider", "auth"],
        ModelKeyTable::Model => &["env_key", "auth_provider"],
    };
    fields
        .iter()
        .copied()
        .filter(|field| table.contains_key(field))
        .collect()
}

fn new_ref(slot: &ModelKeySlot) -> Result<ModelKeyRef, ModelKeyWriteError> {
    new_model_key_ref(slot)
        .ok_or_else(|| config_error("the system random source failed".to_owned()))
}

/// Writes `key_ref` as the table's `api_key`, keeping the comments around the old value.
fn write_ref(table: &mut dyn TableLike, key_ref: &ModelKeyRef) {
    match table.get_mut(FIELD) {
        Some(Item::Value(old)) => {
            let decor = old.decor().clone();
            *old = toml_edit::Value::from(key_ref.to_string());
            *old.decor_mut() = decor;
        }
        Some(item) => *item = toml_edit::value(key_ref.to_string()),
        None => {
            table.insert(FIELD, toml_edit::value(key_ref.to_string()));
        }
    }
}

fn store_keys(
    store: &CredentialStore,
    staged: Vec<(ModelKeySlot, ModelKeyRef, Zeroizing<String>, String)>,
) -> Result<(), ModelKeyWriteError> {
    store.update(|credentials| {
        for (slot, key_ref, key, dest) in staged {
            let binding = ValueBinding {
                origin: USER_ORIGIN,
                server: &slot.owner(),
                dest: &dest,
            };
            if !credentials.insert_value(&key_ref, key, binding) {
                return Err(ModelKeyWriteError::IdTaken);
            }
        }
        Ok(())
    })
}

fn publish_or_take_out(
    store: &CredentialStore,
    path: &Path,
    text: &str,
    ids: &[String],
    publish: Publish<'_>,
) -> Result<(), ModelKeyWriteError> {
    let Err(e) = publish(text) else {
        return Ok(());
    };
    if let Err(cleanup) = store.update(|credentials| {
        credentials.remove_values(ids.iter().map(String::as_str));
        Ok::<_, SecretsError>(())
    }) {
        tracing::warn!(error = %cleanup, "new model API keys stay stored after the failed config write");
    }
    Err(config_error(format!(
        "failed to write {}: {e}",
        path.display()
    )))
}

/// Deletes the key `key_ref` names when `slot`'s table stored it, and says whether it did: a ref
/// copied from a table with the same label never deletes that table's key.
fn drop_own_key(
    store: &CredentialStore,
    slot: &ModelKeySlot,
    key_ref: &ModelKeyRef,
) -> Result<bool, SecretsError> {
    let id = key_ref.id();
    let owner = slot.owner();
    store.update(|credentials| {
        let own = credentials
            .values
            .get(&id)
            .is_some_and(|stored| stored.origin == USER_ORIGIN && stored.server == owner);
        if own {
            credentials.values.remove(&id);
        }
        Ok(own)
    })
}

fn config_error(message: String) -> ModelKeyWriteError {
    ModelKeyWriteError::Config(anyhow::anyhow!(message))
}
