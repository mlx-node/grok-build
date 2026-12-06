//! Write one MCP server definition whose env or header values, args or URL query values may be
//! stored secrets.
//!
//! ```text
//! target secrets ─► a new ref at each argument / query value ─► destination of the result
//! config lock ─► read config ─► entry: keep → saved text · set → new ref · set_plain → text
//!   └► store lock: each kept ref (env, header, argument, query value) still bound to this
//!                  origin, server and destination?
//!                  new values in ─► publish config (a failed publish takes them out again)
//!   └► re-read config: old refs no entry uses any more ─► out of the store
//! ```
//!
//! A definition with no ref, kept or new, never opens the credential store.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use toml::Value as TomlValue;
use toml::map::Map as TomlMap;
use xai_grok_config::mcp_servers::{
    McpServerSource, RefPlace, SecretOrigin, SecretRef, SecretRefKind, query_pairs_raw,
    replace_query_values,
};
use xai_grok_mcp::credentials::{McpCredentialError, open_store};
use xai_grok_secrets::{CredentialStore, SecretsError, ValueBinding, Zeroizing, new_ref};

use super::{McpMissing, McpServerConfig, McpServerTransportConfig, Publish};

#[cfg(test)]
#[path = "mcp_upsert_tests.rs"]
mod tests;

/// What to do with one env (stdio) or header (HTTP) value.
pub enum McpValueEdit {
    /// The value the saved server has under this name, as it is written there.
    Keep,
    /// Store the value in the credential store; config gets a new `secret:` ref.
    Set(Zeroizing<String>),
    /// Write the value into config as it is.
    SetPlain(String),
    /// Leave the name out.
    Delete,
}

impl fmt::Debug for McpValueEdit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            McpValueEdit::Keep => "Keep",
            McpValueEdit::Set(_) => "Set(<redacted>)",
            McpValueEdit::SetPlain(_) => "SetPlain(<redacted>)",
            McpValueEdit::Delete => "Delete",
        })
    }
}

/// A server definition to write. Its env or header map is built from `values` alone (a name not
/// listed is dropped); whatever `config` holds there is ignored. Its args and URL are written as
/// `config` has them, with a new ref at each place of `target_secrets`; a ref already in them is
/// kept only while its value is bound to the server's destination.
pub struct McpServerUpsert {
    pub config: McpServerConfig,
    pub values: BTreeMap<String, McpValueEdit>,
    /// Arguments (stdio) or URL query values (HTTP) to store.
    pub target_secrets: Vec<(RefPlace, Zeroizing<String>)>,
}

impl fmt::Debug for McpServerUpsert {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let places: Vec<String> = self
            .target_secrets
            .iter()
            .map(|(place, _)| place.label())
            .collect();
        f.debug_struct("McpServerUpsert")
            .field("config", &self.config)
            .field("values", &self.values)
            .field("target_secrets", &places)
            .finish()
    }
}

impl McpServerUpsert {
    /// `config` as it is, every env or header value literal.
    pub fn plain(mut config: McpServerConfig) -> McpServerUpsert {
        let values = transport_values_mut(&mut config.transport)
            .take()
            .into_iter()
            .flatten()
            .map(|(key, value)| (key, McpValueEdit::SetPlain(value)))
            .collect();
        McpServerUpsert {
            config,
            values,
            target_secrets: Vec::new(),
        }
    }
}

/// Why an upsert wrote nothing. No variant carries a value.
#[derive(Debug, thiserror::Error)]
pub enum McpUpsertError {
    #[error(
        "{key}: its stored value is bound to the server's old command, URL or config file; send \
         the value again"
    )]
    SecretRebindRequired { key: String },
    #[error("{key}: \"keep\" names no value of the saved server")]
    KeepMissing { key: String },
    #[error(
        "{key} cannot be stored as a secret: the server name and the value name may hold only \
         letters, digits, '-' and '_'; write it as a plain value instead"
    )]
    InvalidSecretName { key: String },
    #[error(
        "secret values need a fixed destination to bind them to (a command on PATH or given as an \
         absolute path, or a URL with a host); store them as plain values instead"
    )]
    NoDestination,
    #[error(
        "{place}: the server has no such place to store a value at (an argument of a stdio \
         server, or a URL query parameter written once in an HTTP server's URL)"
    )]
    NoSuchPlace { place: String },
    #[error("{0}")]
    Store(McpCredentialError),
    #[error(transparent)]
    Config(anyhow::Error),
}

impl McpUpsertError {
    /// Stable code for ACP clients.
    pub fn code(&self) -> &'static str {
        match self {
            McpUpsertError::SecretRebindRequired { .. } => "secret_rebind_required",
            McpUpsertError::KeepMissing { .. }
            | McpUpsertError::InvalidSecretName { .. }
            | McpUpsertError::NoDestination
            | McpUpsertError::NoSuchPlace { .. } => "invalid_secret_field",
            McpUpsertError::Store(e) => e.status(),
            McpUpsertError::Config(_) => "config_error",
        }
    }
}

impl From<SecretsError> for McpUpsertError {
    fn from(e: SecretsError) -> Self {
        McpUpsertError::Store(McpCredentialError::Store(e))
    }
}

/// What the store must do for one upsert, worked out under the config lock.
#[derive(Default)]
struct StorePlan {
    kept: Vec<(String, SecretRef)>,
    new: Vec<(SecretRef, Zeroizing<String>)>,
    /// Ids the replaced entry referred to.
    old_ids: BTreeSet<String>,
}

/// Write `name` into the config file at `path` (user or project): the env or header values as
/// `upsert.values` says, and the server enabled. Also removes it from `disabled_mcp_servers`.
/// Returns the definition as written: refs and plain values, never a stored value.
pub async fn upsert_mcp_server_at(
    path: &Path,
    name: &str,
    upsert: McpServerUpsert,
) -> Result<McpServerConfig, McpUpsertError> {
    let McpServerUpsert {
        mut config,
        values,
        target_secrets,
    } = upsert;
    let kind = match config.transport {
        McpServerTransportConfig::Stdio { .. } => SecretRefKind::Env,
        McpServerTransportConfig::StreamableHttp { .. } => SecretRefKind::Header,
    };
    *transport_values_mut(&mut config.transport) = None;
    let placed = place_target_secrets(&mut config, name, target_secrets)?;
    let kept_targets = target_refs(&config)
        .into_iter()
        .filter(|(_, secret_ref)| !placed.iter().any(|(new, _)| new == secret_ref))
        .collect::<Vec<_>>();
    let origin = config_file_origin(path);
    // After the new refs are in place: a stdio destination hashes the args as written.
    let dest = config.secret_dest(name);
    let plan = Arc::new(Mutex::new(StorePlan::default()));
    let written_config = Arc::new(Mutex::new(None));

    let edit = {
        let plan = Arc::clone(&plan);
        let written_config = Arc::clone(&written_config);
        let name = name.to_owned();
        move |table: &mut TomlMap<String, TomlValue>| -> anyhow::Result<bool> {
            let servers = table
                .entry("mcp_servers")
                .or_insert_with(|| TomlValue::Table(TomlMap::new()))
                .as_table_mut()
                .ok_or_else(|| anyhow::anyhow!("mcp_servers is not a table"))?;
            let old = servers.get(&name);
            let saved = saved_values(old, kind);
            let mut next = StorePlan {
                kept: kept_targets,
                new: placed,
                old_ids: entry_ref_ids(old),
            };
            let mut written = HashMap::new();
            for (key, edit) in values {
                match edit {
                    McpValueEdit::Keep => {
                        let text = saved
                            .get(&key)
                            .ok_or_else(|| McpUpsertError::KeepMissing { key: key.clone() })?;
                        if let Some(secret_ref) = SecretRef::parse(text) {
                            next.kept.push((key.clone(), secret_ref));
                        }
                        written.insert(key, text.clone());
                    }
                    McpValueEdit::Set(value) => {
                        let secret_ref = new_ref(&name, kind, &key).ok_or_else(|| {
                            McpUpsertError::InvalidSecretName { key: key.clone() }
                        })?;
                        written.insert(key, secret_ref.to_string());
                        next.new.push((secret_ref, value));
                    }
                    McpValueEdit::SetPlain(value) => {
                        written.insert(key, value);
                    }
                    McpValueEdit::Delete => {}
                }
            }
            *transport_values_mut(&mut config.transport) = (!written.is_empty()).then_some(written);
            let serialized = TomlValue::try_from(&config)
                .map_err(|e| anyhow::anyhow!("failed to serialize MCP server config: {e}"))?;
            servers.insert(name.clone(), serialized);
            if let Some(arr) = table
                .get_mut("disabled_mcp_servers")
                .and_then(|v| v.as_array_mut())
            {
                arr.retain(|v| v.as_str() != Some(name.as_str()));
                if arr.is_empty() {
                    table.remove("disabled_mcp_servers");
                }
            }
            *plan.lock().unwrap_or_else(PoisonError::into_inner) = next;
            *written_config
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(config);
            Ok(true)
        }
    };

    let commit = {
        let path = path.to_path_buf();
        let name = name.to_owned();
        move |publish: Publish<'_>| -> anyhow::Result<()> {
            let plan = std::mem::take(&mut *plan.lock().unwrap_or_else(PoisonError::into_inner));
            commit_with_store(&path, &name, origin, dest, plan, publish)
        }
    };

    super::rmw_mcp_toml_committing(path, McpMissing::EmptyTable, false, edit, commit)
        .await
        .map_err(|e| {
            e.downcast::<McpUpsertError>()
                .unwrap_or_else(McpUpsertError::Config)
        })?;
    written_config
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .ok_or_else(|| McpUpsertError::Config(anyhow::anyhow!("the config edit did not run")))
}

fn commit_with_store(
    path: &Path,
    name: &str,
    origin: Option<String>,
    dest: Option<String>,
    plan: StorePlan,
    publish: Publish<'_>,
) -> anyhow::Result<()> {
    let StorePlan { kept, new, old_ids } = plan;
    if kept.is_empty() && new.is_empty() && old_ids.is_empty() {
        return publish();
    }
    let store = open_store().map_err(McpUpsertError::Store)?;
    let new_ids: Vec<String> = new.iter().map(|(secret_ref, _)| secret_ref.id()).collect();
    if !kept.is_empty() || !new.is_empty() {
        let (Some(origin), Some(dest)) = (origin.as_deref(), dest.as_deref()) else {
            return Err(McpUpsertError::NoDestination.into());
        };
        let binding = ValueBinding {
            origin,
            server: name,
            dest,
        };
        store.update(|credentials| {
            for (key, secret_ref) in &kept {
                if !credentials.value_is_bound(secret_ref, binding) {
                    return Err(McpUpsertError::SecretRebindRequired { key: key.clone() });
                }
            }
            for (secret_ref, value) in new {
                if !credentials.insert_value(&secret_ref, value, binding) {
                    return Err(McpUpsertError::Config(anyhow::anyhow!(
                        "a new secret id is already taken; try again"
                    )));
                }
            }
            Ok(())
        })?;
    }
    if let Err(e) = publish() {
        remove_values(&store, new_ids.iter().map(String::as_str));
        return Err(e);
    }
    let kept_ids: BTreeSet<String> = kept.iter().map(|(_, secret_ref)| secret_ref.id()).collect();
    drop_unused_values(
        &store,
        path,
        old_ids.difference(&kept_ids).cloned().collect(),
    );
    Ok(())
}

/// After `path` was written: drop the values of `ids` that no server entry in it refers to any
/// more and that are bound to `path`'s origin. A ref copied from another config file names a
/// value of that file, which stays. Best effort: a value left behind is unreachable without a
/// ref, and is only logged.
pub(super) fn drop_unused_values(store: &CredentialStore, path: &Path, ids: BTreeSet<String>) {
    if ids.is_empty() {
        return;
    }
    let Some(origin) = config_file_origin(path) else {
        tracing::warn!(
            path = %path.display(),
            "config file has no secret origin; replaced secret values stay stored"
        );
        return;
    };
    let in_use = match std::fs::read_to_string(path)
        .map_err(anyhow::Error::from)
        .and_then(|text| {
            super::super::persist::parse_existing_config_toml(&text).map_err(Into::into)
        }) {
        Ok(root) => file_ref_ids(&root),
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "config could not be read back; replaced secret values stay stored"
            );
            return;
        }
    };
    let unused: Vec<&str> = ids
        .iter()
        .filter(|id| !in_use.contains(*id))
        .map(String::as_str)
        .collect();
    if unused.is_empty() {
        return;
    }
    if let Err(e) = store.update(|credentials| {
        credentials.remove_values_of_origin(unused.iter().copied(), &origin);
        Ok::<_, SecretsError>(())
    }) {
        tracing::warn!(error = %e, "secret values could not be removed from the credential store");
    }
}

/// The store, opened for [`drop_unused_values`] after a delete.
pub(super) fn open_store_for_cleanup() -> Option<CredentialStore> {
    open_store()
        .inspect_err(|e| {
            tracing::warn!(error = %e, "credential store unavailable; replaced secret values stay stored")
        })
        .ok()
}

fn remove_values<'a>(store: &CredentialStore, ids: impl IntoIterator<Item = &'a str>) {
    let ids: Vec<&str> = ids.into_iter().collect();
    if ids.is_empty() {
        return;
    }
    if let Err(e) = store.update(|credentials| {
        credentials.remove_values(ids.iter().copied());
        Ok::<_, SecretsError>(())
    }) {
        tracing::warn!(error = %e, "secret values could not be removed from the credential store");
    }
}

/// The store origin of a value written into `path`.
pub(super) fn config_file_origin(path: &Path) -> Option<String> {
    if super::is_user_config_path(path) {
        SecretOrigin::UserToml.store_key()
    } else {
        SecretOrigin::from_source(&McpServerSource::ProjectConfig {
            path: path.to_path_buf(),
        })
        .store_key()
    }
}

fn transport_values_mut(
    transport: &mut McpServerTransportConfig,
) -> &mut Option<HashMap<String, String>> {
    match transport {
        McpServerTransportConfig::Stdio { env, .. } => env,
        McpServerTransportConfig::StreamableHttp { headers, .. } => headers,
    }
}

/// Write a new ref of `name` at each place of `targets` in `config`'s args or URL; returns the
/// refs with the values to store under them.
pub(super) fn place_target_secrets(
    config: &mut McpServerConfig,
    name: &str,
    targets: Vec<(RefPlace, Zeroizing<String>)>,
) -> Result<Vec<(SecretRef, Zeroizing<String>)>, McpUpsertError> {
    let mut placed = Vec::with_capacity(targets.len());
    for (place, value) in targets {
        let no_such_place = || McpUpsertError::NoSuchPlace {
            place: place.label(),
        };
        let kind = match (&place, &config.transport) {
            (RefPlace::Arg(_), McpServerTransportConfig::Stdio { .. }) => SecretRefKind::Arg,
            (RefPlace::Query(_), McpServerTransportConfig::StreamableHttp { .. }) => {
                SecretRefKind::Query
            }
            _ => return Err(no_such_place()),
        };
        let secret_ref = new_ref(name, kind, &place.ref_name())
            .ok_or_else(|| McpUpsertError::InvalidSecretName { key: place.label() })?;
        let text = secret_ref.to_string();
        match (&place, &mut config.transport) {
            (RefPlace::Arg(position), McpServerTransportConfig::Stdio { args, .. }) => {
                let arg = position
                    .checked_sub(1)
                    .and_then(|index| args.get_mut(index))
                    .ok_or_else(no_such_place)?;
                *arg = text;
            }
            (RefPlace::Query(param), McpServerTransportConfig::StreamableHttp { url, .. }) => {
                let written = query_pairs_raw(url)
                    .iter()
                    .filter(|pair| pair.name == param)
                    .count();
                if written != 1 {
                    return Err(no_such_place());
                }
                *url = replace_query_values(url, |name, _| (name == param).then(|| text.clone()));
            }
            _ => return Err(no_such_place()),
        }
        placed.push((secret_ref, value));
    }
    Ok(placed)
}

/// Each whole-value ref in `config`'s args or URL query values, labelled by its place.
fn target_refs(config: &McpServerConfig) -> Vec<(String, SecretRef)> {
    match &config.transport {
        McpServerTransportConfig::Stdio { args, .. } => args
            .iter()
            .enumerate()
            .filter_map(|(index, arg)| {
                Some((RefPlace::Arg(index + 1).label(), SecretRef::parse(arg)?))
            })
            .collect(),
        McpServerTransportConfig::StreamableHttp { url, .. } => query_pairs_raw(url)
            .into_iter()
            .filter_map(|pair| {
                Some((
                    RefPlace::Query(pair.name.to_owned()).label(),
                    SecretRef::parse(pair.value?)?,
                ))
            })
            .collect(),
    }
}

/// The saved entry's values of `kind`, as written (refs and `${VAR}` unexpanded).
fn saved_values(entry: Option<&TomlValue>, kind: SecretRefKind) -> BTreeMap<String, String> {
    let field = match kind {
        SecretRefKind::Env => "env",
        SecretRefKind::Header => "headers",
        SecretRefKind::Oauth | SecretRefKind::Arg | SecretRefKind::Query => {
            return BTreeMap::new();
        }
    };
    entry
        .and_then(|entry| entry.get(field))
        .and_then(TomlValue::as_table)
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
        .collect()
}

/// The keys a server entry may write its URL under.
pub(super) const URL_KEYS: [&str; 3] = ["url", "urlTemplate", "url_template"];

/// Store ids of every whole-value ref in one server entry's env, headers, args and URL query
/// values.
pub(super) fn entry_ref_ids(entry: Option<&TomlValue>) -> BTreeSet<String> {
    let Some(entry) = entry else {
        return BTreeSet::new();
    };
    let values = ["env", "headers"]
        .into_iter()
        .filter_map(|field| entry.get(field)?.as_table())
        .flatten()
        .filter_map(|(_, value)| value.as_str());
    let args = entry
        .get("args")
        .and_then(TomlValue::as_array)
        .into_iter()
        .flatten()
        .filter_map(TomlValue::as_str);
    let query_values = URL_KEYS
        .into_iter()
        .filter_map(|key| entry.get(key)?.as_str())
        .flat_map(query_pairs_raw)
        .filter_map(|pair| pair.value);
    values
        .chain(args)
        .chain(query_values)
        .filter_map(SecretRef::parse)
        .map(|secret_ref| secret_ref.id())
        .collect()
}

/// Store ids of every ref any server entry of a config file holds.
fn file_ref_ids(root: &TomlValue) -> BTreeSet<String> {
    root.get("mcp_servers")
        .and_then(TomlValue::as_table)
        .into_iter()
        .flatten()
        .flat_map(|(_, entry)| entry_ref_ids(Some(entry)))
        .collect()
}
