//! Move the env and header values one of the agent's own `config.toml` files holds as text, and
//! the args and URL query values a run selects, into the credential store, leaving `secret:` refs
//! in their place.
//!
//! ```text
//! config lock ─► read file ─► per server:
//!   selected args / query values ─► new refs
//!   destination changed (a stdio one hashes the args) ─► each env or argument ref it holds
//!     gets a new ref ─► destination of the edited definition
//!   literal env (stdio) or header (HTTP) values ─► new refs bound to that destination
//!   (comments and layout kept by toml_edit)
//!   ─► store lock: each old ref bound to the old destination? (no ─► nothing written)
//!      values in, old refs' values copied under their new refs ─► publish config
//!      (a failed publish takes the new values out)
//!   ─► old refs' values still bound to the old destination out of the store
//! ```
//!
//! The config file is written only after the store holds every value, and the values of the
//! refs it replaces stay until it is written, so a crash in between leaves a file whose refs
//! still resolve (and unused values in the store); running again moves the literals.
//! Files other tools own (`.mcp.json`, `~/.claude.json`, Cursor, plugins) are never written.
//! An argument or query value moves only when selected: a stored value makes a stdio server run in
//! its config's folder, so a guess must never move one.

use std::collections::BTreeSet;
use std::path::Path;

use toml::Value as TomlValue;
use toml_edit::{Item, TableLike};
use xai_grok_config::mcp_servers::{
    ConfiguredValue, RefPlace, SecretRef, SecretRefKind, ValueClass, decode_query_value,
    literal_value, query_pairs_raw, replace_query_values, variable_set_here,
};
use xai_grok_mcp::credentials::{McpCredentialError, open_store};
use xai_grok_secrets::{CredentialStore, SecretsError, ValueBinding, Zeroizing, new_ref};

use super::upsert::{URL_KEYS, config_file_origin, place_target_secrets};
use super::{
    McpServerConfig, McpServerTransportConfig, McpUpsertError, parse_mcp_servers_from_toml,
};
use crate::mcp_doctor::{TargetFinding, target_findings};

#[cfg(test)]
#[path = "mcp_migrate_tests.rs"]
mod tests;

/// One env, header, argument or URL query value of one server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpValueName {
    pub server: String,
    pub place: RefPlace,
}

impl McpValueName {
    /// `server.KEY`, `server argument N` or `server URL query parameter P`.
    pub fn qualified(&self) -> String {
        match &self.place {
            RefPlace::Value(name) => format!("{}.{name}", self.server),
            place => format!("{} {}", self.server, place.label()),
        }
    }
}

/// Why a written value was left in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpMigrateSkip {
    /// The server takes setup values that are filled into its definition when it starts.
    NeedsSetup,
    /// The server has no fixed destination to bind the value to: its URL has no host, or its
    /// command is a relative path.
    NoDestination,
    /// The server or value name holds a character a ref cannot.
    InvalidName,
    /// The definition cannot be read as an MCP server.
    UnreadableDefinition,
    /// Headers of a stdio server, or env of an HTTP server: the server never sends it.
    UnusedField,
    /// The value has a `${VAR:-text}` fallback; a stored value is not expanded, so moving it
    /// would change what the server gets.
    EnvFallback,
    /// The value names an environment variable set where migrate runs; a stored value is not
    /// expanded, so moving it would change what the server gets.
    NamesSetVariable,
    /// The selected argument is not in the server's args, or the selected query parameter is not
    /// written exactly once in its URL.
    NoSuchPlace,
    /// An argument was selected for a server with a URL, or a query value for one that runs a
    /// command.
    WrongTransport,
    /// The selected value is empty, `${VAR}`, a `secret:` ref, or a query value whose
    /// percent-escapes are not UTF-8: there is no text to move.
    NotALiteral,
}

impl McpMigrateSkip {
    pub fn describe(self) -> &'static str {
        match self {
            McpMigrateSkip::NeedsSetup => "the server takes setup values",
            McpMigrateSkip::NoDestination => {
                "the server has no fixed destination to bind the value to: a URL with no host, or \
                 a relative command path"
            }
            McpMigrateSkip::InvalidName => {
                "a ref holds only letters, digits, '-' and '_' in the server and value names"
            }
            McpMigrateSkip::UnreadableDefinition => "the server definition cannot be read",
            McpMigrateSkip::UnusedField => "this server's transport does not send it",
            McpMigrateSkip::EnvFallback => {
                "the value has a ${VAR:-text} fallback; move the fallback text out first"
            }
            McpMigrateSkip::NamesSetVariable => {
                "the value names an environment variable that is set here, so the stored value \
                 would differ from what the server gets; write each $ that belongs to the value as $$"
            }
            McpMigrateSkip::NoSuchPlace => {
                "the server has no such argument, or its URL does not have this query parameter \
                 exactly once"
            }
            McpMigrateSkip::WrongTransport => {
                "--arg is for servers that run a command and --query for servers with a URL"
            }
            McpMigrateSkip::NotALiteral => {
                "it is empty, a ${VAR} reference, a secret ref, or a query value that does not \
                 decode: there is no text to move"
            }
        }
    }
}

/// What [`migrate_mcp_secrets_at`] did to one config file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct McpSecretsMigration {
    /// Values now in the credential store; the file holds refs for them.
    pub moved: Vec<McpValueName>,
    /// Values still written in the file as text.
    pub skipped: Vec<(McpValueName, McpMigrateSkip)>,
    /// Arguments and URL parts of this file's servers that look like secrets, by server; set only
    /// by a run that selects none.
    pub flagged: Vec<(String, TargetFinding)>,
}

/// A value staged for the store, and the ref the file gets for it.
struct Staged {
    secret_ref: SecretRef,
    value: Zeroizing<String>,
    server: String,
    dest: String,
}

/// A ref a server holds whose destination changes: its value is copied under `new`, bound to
/// `to`, and the value under `old` stays bound to `from` until the edited file is written.
struct CopiedRef {
    old: SecretRef,
    new: SecretRef,
    /// Where `old` is written, for messages.
    name: McpValueName,
    from: String,
    to: String,
}

/// The edited file and what goes into the store.
#[derive(Default)]
struct Plan {
    text: String,
    staged: Vec<Staged>,
    copies: Vec<CopiedRef>,
    report: McpSecretsMigration,
}

/// What the agent says when its own config files hold `count` secret values as text (MCP values
/// and model API keys); `None` for none.
pub fn plaintext_values_warning(count: usize) -> Option<String> {
    (count > 0).then(|| {
        format!(
            "{count} secret value{} written in config.toml as text; run `mlx agent secrets \
             migrate` to move {} into the credential store.",
            if count == 1 { " is" } else { "s are" },
            if count == 1 { "it" } else { "them" }
        )
    })
}

/// Move the literal env and header values of `path` (the user or a project `config.toml`) into
/// the credential store, each as the server gets it ([`literal_value`]: `$$` is one `$`). A file
/// with none is not written and the store is not opened.
pub async fn migrate_mcp_secrets_at(
    path: &Path,
    selections: &[McpValueName],
) -> Result<McpSecretsMigration, McpUpsertError> {
    let is_user = super::is_user_config_path(path);
    let path = path.to_path_buf();
    let selections = selections.to_vec();
    let guard = super::super::persist::lock_config_writes()
        .await
        .map_err(|e| McpUpsertError::Config(e.into()))?;
    guard
        .run_blocking(move |lock| {
            if is_user {
                let (dest, original) = super::super::persist::read_follow_bound(&path)
                    .map_err(|e| read_error(&path, e))?;
                migrate_text(&path, &original, &selections, &open_store, |text| {
                    super::super::persist::atomic_write_follow_bound(lock, &path, &dest, text)
                })
            } else {
                let (dest, original) = xai_grok_config::config_write::read_config(
                    &path,
                    xai_grok_config::config_write::ConfigLeaf::Replace,
                )
                .map_err(|e| read_error(&path, e))?;
                migrate_text(&path, &original, &selections, &open_store, |text| {
                    lock.publish_to(&path, &dest, text)
                })
            }
        })
        .await
        .map_err(|e| McpUpsertError::Config(anyhow::anyhow!("config write task failed: {e}")))?
}

/// The server names of `path`'s `[mcp_servers]` table, read as [`migrate_mcp_secrets_at`] reads
/// the file; a missing file has none.
pub fn mcp_server_names_at(path: &Path) -> Result<BTreeSet<String>, McpUpsertError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(e) => return Err(read_error(path, e)),
    };
    let root = super::super::persist::parse_existing_config_toml(&text)
        .map_err(|e| unparseable(path, &e))?;
    Ok(root
        .get("mcp_servers")
        .and_then(TomlValue::as_table)
        .map(|servers| servers.keys().cloned().collect())
        .unwrap_or_default())
}

fn unparseable(path: &Path, e: &dyn std::fmt::Display) -> McpUpsertError {
    McpUpsertError::Config(anyhow::anyhow!(
        "refusing to rewrite unparseable {}: {e}; fix the syntax before retrying",
        path.display()
    ))
}

fn read_error(path: &Path, e: std::io::Error) -> McpUpsertError {
    McpUpsertError::Config(anyhow::anyhow!("failed to read {}: {e}", path.display()))
}

/// Plan the edit of `original`, store the values, then `publish` the edited text. Runs under the
/// config lock.
fn migrate_text(
    path: &Path,
    original: &str,
    selections: &[McpValueName],
    open_store: &dyn Fn() -> Result<CredentialStore, McpCredentialError>,
    publish: impl FnOnce(&str) -> std::io::Result<()>,
) -> Result<McpSecretsMigration, McpUpsertError> {
    let Plan {
        text,
        staged,
        copies,
        report,
    } = plan(path, original, selections)?;
    if staged.is_empty() {
        return Ok(report);
    }
    let origin = config_file_origin(path).ok_or_else(|| {
        McpUpsertError::Config(anyhow::anyhow!(
            "{} is not a config file stored values can be bound to",
            path.display()
        ))
    })?;
    let store = open_store().map_err(McpUpsertError::Store)?;
    let new_ids: Vec<String> = staged
        .iter()
        .map(|staged| staged.secret_ref.id())
        .chain(copies.iter().map(|copied| copied.new.id()))
        .collect();
    let id_taken = || {
        McpUpsertError::Config(anyhow::anyhow!(
            "a new secret id is already taken; try again"
        ))
    };
    store.update(|credentials| {
        for copied in &copies {
            let from = ValueBinding {
                origin: &origin,
                server: &copied.name.server,
                dest: &copied.from,
            };
            if !credentials.value_is_bound(&copied.old, from) {
                return Err(McpUpsertError::SecretRebindRequired {
                    key: copied.name.qualified(),
                });
            }
            if !credentials.copy_value(&copied.old, from, &copied.new, &copied.to) {
                return Err(id_taken());
            }
        }
        for staged in staged {
            let binding = ValueBinding {
                origin: &origin,
                server: &staged.server,
                dest: &staged.dest,
            };
            if !credentials.insert_value(&staged.secret_ref, staged.value, binding) {
                return Err(id_taken());
            }
        }
        Ok(())
    })?;
    if let Err(e) = publish(&text) {
        if let Err(cleanup) = store.update(|credentials| {
            credentials.remove_values(new_ids.iter().map(String::as_str));
            Ok::<_, SecretsError>(())
        }) {
            tracing::warn!(error = %cleanup, "moved MCP values stay stored after the failed config write");
        }
        return Err(McpUpsertError::Config(anyhow::anyhow!(
            "failed to write {}: {e}",
            path.display()
        )));
    }
    retire_copied(&store, &origin, &copies);
    Ok(report)
}

/// After the edited file is written: drop the value of each copied ref's old ref that is still
/// bound to the old destination. Best effort: a value left behind is unreachable without a ref,
/// and is only logged.
fn retire_copied(store: &CredentialStore, origin: &str, copies: &[CopiedRef]) {
    if copies.is_empty() {
        return;
    }
    if let Err(e) = store.update(|credentials| {
        for copied in copies {
            let from = ValueBinding {
                origin,
                server: &copied.name.server,
                dest: &copied.from,
            };
            if credentials.value_is_bound(&copied.old, from) {
                credentials.remove_values([copied.old.id().as_str()]);
            }
        }
        Ok::<_, SecretsError>(())
    }) {
        tracing::warn!(error = %e, "the values of replaced MCP refs stay stored after the config write");
    }
}

fn plan(path: &Path, original: &str, selections: &[McpValueName]) -> Result<Plan, McpUpsertError> {
    if original.trim().is_empty() {
        return Ok(Plan {
            text: original.to_owned(),
            ..Plan::default()
        });
    }
    let mut doc =
        xai_grok_config::toml_de::parse_document(original).map_err(|e| unparseable(path, &e))?;
    let root = super::super::persist::parse_existing_config_toml(original)
        .map_err(|e| unparseable(path, &e))?;
    let configs = parse_mcp_servers_from_toml(&root);
    let mut plan = Plan::default();
    let Some(servers) = doc.get_mut("mcp_servers").and_then(Item::as_table_like_mut) else {
        return Ok(Plan {
            text: original.to_owned(),
            ..plan
        });
    };
    let names: Vec<String> = servers.iter().map(|(name, _)| name.to_owned()).collect();
    for server in names {
        let Some(entry) = servers.get_mut(&server).and_then(Item::as_table_like_mut) else {
            continue;
        };
        let config = configs.get(&server);
        let mut places: Vec<&RefPlace> = Vec::new();
        for selection in selections.iter().filter(|s| s.server == server) {
            if !places.contains(&&selection.place) {
                places.push(&selection.place);
            }
        }
        plan_server(&server, config, entry, &places, &mut plan);
        if selections.is_empty()
            && let Some(config) = config
        {
            plan.report.flagged.extend(
                target_findings(&config.written_target())
                    .into_iter()
                    .map(|finding| (server.clone(), finding)),
            );
        }
    }
    plan.text = doc.to_string();
    Ok(plan)
}

/// Stage `server`'s selected args and query values, then its literal env or header values, each
/// bound to the destination of the definition with its new refs, and write the refs into `entry`.
/// When the selected args change the destination, each ref the server holds is copied under a
/// new ref written in its place.
fn plan_server(
    server: &str,
    config: Option<&McpServerConfig>,
    entry: &mut dyn TableLike,
    places: &[&RefPlace],
    plan: &mut Plan,
) {
    let name_of = |place: &RefPlace| McpValueName {
        server: server.to_owned(),
        place: place.clone(),
    };
    let old_dest = config.and_then(|config| config.secret_dest(server));
    let mut edited = config.cloned();
    let mut chosen = Vec::new();
    for &place in places {
        let placed = select(server, config, &*entry, place).and_then(|value| {
            let edited = edited
                .as_mut()
                .ok_or(McpMigrateSkip::UnreadableDefinition)?;
            place_target_secrets(edited, server, vec![(place.clone(), value)]).map_err(
                |e| match e {
                    McpUpsertError::InvalidSecretName { .. } => McpMigrateSkip::InvalidName,
                    _ => McpMigrateSkip::NoSuchPlace,
                },
            )
        });
        match placed {
            Ok(placed) => chosen.extend(
                placed
                    .into_iter()
                    .map(|(secret_ref, value)| (place, secret_ref, value)),
            ),
            Err(skip) => plan.report.skipped.push((name_of(place), skip)),
        }
    }
    // Only a stdio destination changes here: it hashes the args, while an HTTP one is the URL's
    // origin, which no selection edits.
    let mut copies = Vec::new();
    if let (Some(from), Some(edited)) = (&old_dest, edited.as_mut())
        && !chosen.is_empty()
        && edited.secret_dest(server).is_some_and(|to| to != *from)
    {
        match new_refs_for(stdio_refs(&*entry)) {
            Some(pairs) => {
                if let McpServerTransportConfig::Stdio { args, .. } = &mut edited.transport {
                    for (old, new, _) in &pairs {
                        let (old, new) = (old.to_string(), new.to_string());
                        args.iter_mut()
                            .filter(|arg| **arg == old)
                            .for_each(|arg| new.clone_into(arg));
                    }
                }
                copies = pairs;
            }
            None => {
                for (place, ..) in chosen.drain(..) {
                    plan.report
                        .skipped
                        .push((name_of(place), McpMigrateSkip::InvalidName));
                }
            }
        }
    }
    let dest = if chosen.is_empty() {
        old_dest.clone()
    } else {
        edited
            .as_ref()
            .and_then(|config| config.secret_dest(server))
    };
    for (place, secret_ref, value) in chosen {
        let Some(dest) = &dest else {
            plan.report
                .skipped
                .push((name_of(place), McpMigrateSkip::NoDestination));
            continue;
        };
        write_ref(entry, place, &secret_ref.to_string());
        plan.staged.push(Staged {
            secret_ref,
            value,
            server: server.to_owned(),
            dest: dest.clone(),
        });
        plan.report.moved.push(name_of(place));
    }
    if let (Some(from), Some(to)) = (&old_dest, &dest) {
        for (old, new, place) in copies {
            replace_stdio_ref(entry, &old.to_string(), &new.to_string());
            plan.copies.push(CopiedRef {
                old,
                new,
                name: name_of(&place),
                from: from.clone(),
                to: to.clone(),
            });
        }
    }
    for field in ["env", "headers"] {
        let Some(values) = entry.get_mut(field).and_then(Item::as_table_like_mut) else {
            continue;
        };
        let literals: Vec<(String, String)> = values
            .iter()
            .filter_map(|(name, item)| {
                let value = item.as_str()?;
                ConfiguredValue::describe(name, value)
                    .plaintext
                    .then(|| (name.to_owned(), value.to_owned()))
            })
            .collect();
        for (name, value) in literals {
            let value = Zeroizing::new(value);
            let id = name_of(&RefPlace::Value(name.clone()));
            if matches!(ValueClass::of(&value), ValueClass::EnvFallback { .. }) {
                plan.report.skipped.push((id, McpMigrateSkip::EnvFallback));
                continue;
            }
            if variable_set_here(&value).is_some() {
                plan.report
                    .skipped
                    .push((id, McpMigrateSkip::NamesSetVariable));
                continue;
            }
            let target = match target(config, field, dest.as_deref()) {
                Ok(target) => target,
                Err(skip) => {
                    plan.report.skipped.push((id, skip));
                    continue;
                }
            };
            let Some(secret_ref) = new_ref(server, target.kind, &name) else {
                plan.report.skipped.push((id, McpMigrateSkip::InvalidName));
                continue;
            };
            if let Some(slot) = values.get_mut(&name).and_then(Item::as_value_mut) {
                replace_keeping_decor(slot, secret_ref.to_string());
            }
            plan.staged.push(Staged {
                secret_ref,
                value: Zeroizing::new(literal_value(&value)),
                server: server.to_owned(),
                dest: target.dest,
            });
            plan.report.moved.push(id);
        }
    }
}

/// The value the server gets at `place`, read from `entry` as written, or why it cannot move.
fn select(
    server: &str,
    config: Option<&McpServerConfig>,
    entry: &dyn TableLike,
    place: &RefPlace,
) -> Result<Zeroizing<String>, McpMigrateSkip> {
    let config = config.ok_or(McpMigrateSkip::UnreadableDefinition)?;
    let raw = match (place, &config.transport) {
        (RefPlace::Arg(position), McpServerTransportConfig::Stdio { .. }) => {
            written_arg(entry, *position)
        }
        (RefPlace::Query(param), McpServerTransportConfig::StreamableHttp { .. }) => {
            written_query_value(entry, param)
        }
        (RefPlace::Arg(_) | RefPlace::Query(_), _) => {
            return Err(McpMigrateSkip::WrongTransport);
        }
        (RefPlace::Value(_), _) => None,
    }
    .map(Zeroizing::new)
    .ok_or(McpMigrateSkip::NoSuchPlace)?;
    if !ConfiguredValue::describe("", &raw).plaintext {
        return Err(McpMigrateSkip::NotALiteral);
    }
    if matches!(ValueClass::of(&raw), ValueClass::EnvFallback { .. }) {
        return Err(McpMigrateSkip::EnvFallback);
    }
    if variable_set_here(&raw).is_some() {
        return Err(McpMigrateSkip::NamesSetVariable);
    }
    if config.setup.is_some() {
        return Err(McpMigrateSkip::NeedsSetup);
    }
    if config.secret_dest(server).is_none() {
        return Err(McpMigrateSkip::NoDestination);
    }
    let value = Zeroizing::new(literal_value(&raw));
    match place {
        RefPlace::Query(_) => decode_query_value(&value)
            .map(Zeroizing::new)
            .ok_or(McpMigrateSkip::NotALiteral),
        RefPlace::Arg(_) | RefPlace::Value(_) => Ok(value),
    }
}

/// Each whole-value ref of a stdio entry's env values and args, with where it is written.
fn stdio_refs(entry: &dyn TableLike) -> Vec<(RefPlace, SecretRef)> {
    let env = entry
        .get("env")
        .and_then(Item::as_table_like)
        .into_iter()
        .flat_map(|values| values.iter())
        .filter_map(|(name, item)| {
            Some((
                RefPlace::Value(name.to_owned()),
                SecretRef::parse(item.as_str()?)?,
            ))
        });
    let args = entry
        .get("args")
        .and_then(Item::as_array)
        .into_iter()
        .flat_map(|args| args.iter().enumerate())
        .filter_map(|(index, arg)| {
            Some((RefPlace::Arg(index + 1), SecretRef::parse(arg.as_str()?)?))
        });
    env.chain(args).collect()
}

/// A new ref, with a fresh nonce, for each distinct ref of `held`, with where the old one is
/// first written. `None` when the system random source failed.
fn new_refs_for(held: Vec<(RefPlace, SecretRef)>) -> Option<Vec<(SecretRef, SecretRef, RefPlace)>> {
    let mut pairs: Vec<(SecretRef, SecretRef, RefPlace)> = Vec::new();
    for (place, old) in held {
        if pairs.iter().any(|(seen, ..)| *seen == old) {
            continue;
        }
        let new = new_ref(old.server(), old.kind(), old.name())?;
        pairs.push((old, new, place));
    }
    Some(pairs)
}

/// Write `new` at each env value and argument of a stdio `entry` that is the whole value `old`.
fn replace_stdio_ref(entry: &mut dyn TableLike, old: &str, new: &str) {
    if let Some(env) = entry.get_mut("env").and_then(Item::as_table_like_mut) {
        for (_, item) in env.iter_mut() {
            if let Some(slot) = item.as_value_mut()
                && slot.as_str() == Some(old)
            {
                replace_keeping_decor(slot, new.to_owned());
            }
        }
    }
    if let Some(args) = entry.get_mut("args").and_then(Item::as_array_mut) {
        for slot in args.iter_mut() {
            if slot.as_str() == Some(old) {
                replace_keeping_decor(slot, new.to_owned());
            }
        }
    }
}

/// Argument `position` (1-based) of `entry` as written.
fn written_arg(entry: &dyn TableLike, position: usize) -> Option<String> {
    entry
        .get("args")?
        .as_array()?
        .get(position.checked_sub(1)?)?
        .as_str()
        .map(str::to_owned)
}

/// The raw value of query parameter `param` of `entry`'s URL, when it is written exactly once; a
/// bare `param` has an empty value.
fn written_query_value(entry: &dyn TableLike, param: &str) -> Option<String> {
    let url = URL_KEYS
        .into_iter()
        .find_map(|key| entry.get(key)?.as_str())?;
    let mut pairs = query_pairs_raw(url)
        .into_iter()
        .filter(|pair| pair.name == param);
    let pair = pairs.next()?;
    pairs
        .next()
        .is_none()
        .then(|| pair.value.unwrap_or_default().to_owned())
}

/// Put `text` at `place` of `entry`: the whole argument, or the value of the query parameter.
fn write_ref(entry: &mut dyn TableLike, place: &RefPlace, text: &str) {
    let slot = match place {
        RefPlace::Arg(position) => entry
            .get_mut("args")
            .and_then(Item::as_array_mut)
            .and_then(|args| args.get_mut(position.checked_sub(1)?)),
        RefPlace::Query(_) => URL_KEYS
            .into_iter()
            .find(|key| entry.get(key).and_then(Item::as_str).is_some())
            .and_then(|key| entry.get_mut(key))
            .and_then(Item::as_value_mut),
        RefPlace::Value(_) => None,
    };
    let Some(slot) = slot else {
        return;
    };
    let new = match place {
        RefPlace::Query(param) => slot.as_str().map(|url| {
            replace_query_values(url, |name, _| (name == param).then(|| text.to_owned()))
        }),
        RefPlace::Arg(_) | RefPlace::Value(_) => Some(text.to_owned()),
    };
    if let Some(new) = new {
        replace_keeping_decor(slot, new);
    }
}

fn replace_keeping_decor(slot: &mut toml_edit::Value, text: String) {
    let decor = slot.decor().clone();
    *slot = toml_edit::Value::from(text);
    *slot.decor_mut() = decor;
}

struct Target {
    kind: SecretRefKind,
    dest: String,
}

/// The ref kind of `config`'s values in `field` and the destination they are bound to (`dest`, that
/// of the definition as written after this run), or why they cannot be stored.
fn target(
    config: Option<&McpServerConfig>,
    field: &str,
    dest: Option<&str>,
) -> Result<Target, McpMigrateSkip> {
    let config = config.ok_or(McpMigrateSkip::UnreadableDefinition)?;
    let kind = config.value_ref_kind();
    let sent = match kind {
        SecretRefKind::Env => "env",
        SecretRefKind::Header
        | SecretRefKind::Oauth
        | SecretRefKind::Arg
        | SecretRefKind::Query => "headers",
    };
    if field != sent {
        return Err(McpMigrateSkip::UnusedField);
    }
    if config.setup.is_some() {
        return Err(McpMigrateSkip::NeedsSetup);
    }
    let dest = dest.ok_or(McpMigrateSkip::NoDestination)?.to_owned();
    Ok(Target { kind, dest })
}
