//! Move the env and header values one of the agent's own `config.toml` files holds as text into
//! the credential store, leaving `secret:` refs in their place.
//!
//! ```text
//! config lock ─► read file ─► each server's literal env (stdio) or header (HTTP) values
//!   ─► new ref per value (comments and layout kept by toml_edit)
//!   ─► store lock: values in ─► publish config (a failed publish takes them out again)
//! ```
//!
//! The config file is written only after the store holds every value, so a crash in between
//! leaves the literals in place (and unused values in the store); running again moves them.
//! Files other tools own (`.mcp.json`, `~/.claude.json`, Cursor, plugins) are never written.

use std::path::Path;

use xai_grok_config::mcp_servers::{
    ConfiguredValue, SecretRef, SecretRefKind, ValueClass, literal_value, variable_set_here,
};
use xai_grok_mcp::credentials::{McpCredentialError, open_store};
use xai_grok_secrets::{CredentialStore, SecretsError, ValueBinding, Zeroizing, new_ref};

use super::upsert::config_file_origin;
use super::{McpServerConfig, McpUpsertError, parse_mcp_servers_from_toml};

#[cfg(test)]
#[path = "mcp_migrate_tests.rs"]
mod tests;

/// One env or header value of one server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpValueName {
    pub server: String,
    pub name: String,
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
}

/// A value staged for the store, and the ref the file gets for it.
struct Staged {
    secret_ref: SecretRef,
    value: Zeroizing<String>,
    server: String,
    dest: String,
}

/// The edited file and what goes into the store.
struct Plan {
    text: String,
    staged: Vec<Staged>,
    report: McpSecretsMigration,
}

/// What the agent says when its own config files hold `count` env or header values as text;
/// `None` for none.
pub fn plaintext_values_warning(count: usize) -> Option<String> {
    (count > 0).then(|| {
        format!(
            "{count} MCP env or header value{} written in config.toml as text; run `mlx agent mcp \
             secrets migrate` to move {} into the credential store.",
            if count == 1 { " is" } else { "s are" },
            if count == 1 { "it" } else { "them" }
        )
    })
}

/// Move the literal env and header values of `path` (the user or a project `config.toml`) into
/// the credential store, each as the server gets it ([`literal_value`]: `$$` is one `$`). A file
/// with none is not written and the store is not opened.
pub async fn migrate_mcp_secrets_at(path: &Path) -> Result<McpSecretsMigration, McpUpsertError> {
    let is_user = super::is_user_config_path(path);
    let path = path.to_path_buf();
    let guard = super::super::persist::lock_config_writes()
        .await
        .map_err(|e| McpUpsertError::Config(e.into()))?;
    guard
        .run_blocking(move |lock| {
            if is_user {
                let (dest, original) = super::super::persist::read_follow_bound(&path)
                    .map_err(|e| read_error(&path, e))?;
                migrate_text(&path, &original, &open_store, |text| {
                    super::super::persist::atomic_write_follow_bound(lock, &path, &dest, text)
                })
            } else {
                let (dest, original) = xai_grok_config::config_write::read_config(
                    &path,
                    xai_grok_config::config_write::ConfigLeaf::Replace,
                )
                .map_err(|e| read_error(&path, e))?;
                migrate_text(&path, &original, &open_store, |text| {
                    lock.publish_to(&path, &dest, text)
                })
            }
        })
        .await
        .map_err(|e| McpUpsertError::Config(anyhow::anyhow!("config write task failed: {e}")))?
}

fn read_error(path: &Path, e: std::io::Error) -> McpUpsertError {
    McpUpsertError::Config(anyhow::anyhow!("failed to read {}: {e}", path.display()))
}

/// Plan the edit of `original`, store the values, then `publish` the edited text. Runs under the
/// config lock.
fn migrate_text(
    path: &Path,
    original: &str,
    open_store: &dyn Fn() -> Result<CredentialStore, McpCredentialError>,
    publish: impl FnOnce(&str) -> std::io::Result<()>,
) -> Result<McpSecretsMigration, McpUpsertError> {
    let Plan {
        text,
        staged,
        report,
    } = plan(path, original)?;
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
    let ids: Vec<String> = staged.iter().map(|s| s.secret_ref.id()).collect();
    store.update(|credentials| {
        for staged in staged {
            let binding = ValueBinding {
                origin: &origin,
                server: &staged.server,
                dest: &staged.dest,
            };
            if !credentials.insert_value(&staged.secret_ref, staged.value, binding) {
                return Err(McpUpsertError::Config(anyhow::anyhow!(
                    "a new secret id is already taken; try again"
                )));
            }
        }
        Ok(())
    })?;
    if let Err(e) = publish(&text) {
        if let Err(cleanup) = store.update(|credentials| {
            credentials.remove_values(ids.iter().map(String::as_str));
            Ok::<_, SecretsError>(())
        }) {
            tracing::warn!(error = %cleanup, "moved MCP values stay stored after the failed config write");
        }
        return Err(McpUpsertError::Config(anyhow::anyhow!(
            "failed to write {}: {e}",
            path.display()
        )));
    }
    Ok(report)
}

fn plan(path: &Path, original: &str) -> Result<Plan, McpUpsertError> {
    let mut report = McpSecretsMigration::default();
    if original.trim().is_empty() {
        return Ok(Plan {
            text: original.to_owned(),
            staged: Vec::new(),
            report,
        });
    }
    let unparseable = |e: &dyn std::fmt::Display| {
        McpUpsertError::Config(anyhow::anyhow!(
            "refusing to rewrite unparseable {}: {e}; fix the syntax before retrying",
            path.display()
        ))
    };
    let mut doc =
        xai_grok_config::toml_de::parse_document(original).map_err(|e| unparseable(&e))?;
    let root =
        super::super::persist::parse_existing_config_toml(original).map_err(|e| unparseable(&e))?;
    let configs = parse_mcp_servers_from_toml(&root);
    let mut staged = Vec::new();
    let Some(servers) = doc
        .get_mut("mcp_servers")
        .and_then(toml_edit::Item::as_table_like_mut)
    else {
        return Ok(Plan {
            text: original.to_owned(),
            staged,
            report,
        });
    };
    let names: Vec<String> = servers.iter().map(|(name, _)| name.to_owned()).collect();
    for server in names {
        let Some(entry) = servers
            .get_mut(&server)
            .and_then(toml_edit::Item::as_table_like_mut)
        else {
            continue;
        };
        let config = configs.get(&server);
        for field in ["env", "headers"] {
            let Some(values) = entry
                .get_mut(field)
                .and_then(toml_edit::Item::as_table_like_mut)
            else {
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
                let id = McpValueName {
                    server: server.clone(),
                    name: name.clone(),
                };
                if matches!(ValueClass::of(&value), ValueClass::EnvFallback { .. }) {
                    report.skipped.push((id, McpMigrateSkip::EnvFallback));
                    continue;
                }
                if variable_set_here(&value).is_some() {
                    report.skipped.push((id, McpMigrateSkip::NamesSetVariable));
                    continue;
                }
                let target = match target(&server, config, field) {
                    Ok(target) => target,
                    Err(skip) => {
                        report.skipped.push((id, skip));
                        continue;
                    }
                };
                let Some(secret_ref) = new_ref(&server, target.kind, &name) else {
                    report.skipped.push((id, McpMigrateSkip::InvalidName));
                    continue;
                };
                if let Some(slot) = values
                    .get_mut(&name)
                    .and_then(toml_edit::Item::as_value_mut)
                {
                    let decor = slot.decor().clone();
                    *slot = toml_edit::Value::from(secret_ref.to_string());
                    *slot.decor_mut() = decor;
                }
                staged.push(Staged {
                    secret_ref,
                    value: Zeroizing::new(literal_value(&value)),
                    server: server.clone(),
                    dest: target.dest,
                });
                report.moved.push(id);
            }
        }
    }
    Ok(Plan {
        text: doc.to_string(),
        staged,
        report,
    })
}

struct Target {
    kind: SecretRefKind,
    dest: String,
}

/// The ref kind and destination of `server`'s values in `field`, or why they cannot be stored.
fn target(
    server: &str,
    config: Option<&McpServerConfig>,
    field: &str,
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
    let dest = config
        .secret_dest(server)
        .ok_or(McpMigrateSkip::NoDestination)?;
    Ok(Target { kind, dest })
}
