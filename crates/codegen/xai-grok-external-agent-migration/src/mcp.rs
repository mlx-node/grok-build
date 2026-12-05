use super::error::MigrationError;

use toml::Value as TomlValue;
use toml::map::Map as TomlMap;
use tracing::warn;
use xai_grok_config::mcp_servers::{
    SecretRef, SecretRefKind, ValueClass, literal_value, value_stays_literal, variable_set_here,
};
use xai_grok_config::{McpServerConfig, McpServerTransportConfig};
use xai_grok_secrets::{Zeroizing, new_ref};

/// A value taken out of an imported server: stored under `secret_ref`, bound to `server` and
/// `dest`, before the config that names the ref is written.
pub(super) struct StagedValue {
    pub(super) secret_ref: SecretRef,
    pub(super) value: Zeroizing<String>,
    pub(super) server: String,
    pub(super) dest: String,
}

/// Add the servers `table` lacks. Their env (stdio) or header (HTTP) values are written as refs
/// and returned to be stored as the server gets them ([`literal_value`]: `$$` is one `$`), unless
/// they hold nothing secret (see [`value_stays_literal`]). `origin` is the store key of the config
/// being written.
pub(super) fn merge_mcp_servers(
    table: &mut TomlMap<String, TomlValue>,
    servers: &[(&str, &McpServerConfig)],
    origin: Option<&str>,
) -> Result<(usize, Vec<StagedValue>), MigrationError> {
    let mcp = table
        .entry("mcp_servers")
        .or_insert_with(|| TomlValue::Table(TomlMap::new()));
    let mcp_table = mcp.as_table_mut().ok_or(MigrationError::NotATable {
        section: "[mcp_servers]",
    })?;

    let mut count = 0;
    let mut staged = Vec::new();
    for (name, config) in servers {
        if mcp_table.contains_key(*name) {
            continue;
        }
        let mut config = (*config).clone();
        stage_secret_values(name, &mut config, origin, &mut staged);
        let serialized =
            toml::Value::try_from(&config).map_err(|source| MigrationError::McpSerialize {
                name: (*name).to_string(),
                source,
            })?;
        mcp_table.insert((*name).to_string(), serialized);
        count += 1;
    }
    Ok((count, staged))
}

fn stage_secret_values(
    name: &str,
    config: &mut McpServerConfig,
    origin: Option<&str>,
    staged: &mut Vec<StagedValue>,
) {
    let dest = config.secret_dest(name);
    let (kind, values) = match &mut config.transport {
        McpServerTransportConfig::Stdio { env, .. } => (SecretRefKind::Env, env),
        McpServerTransportConfig::StreamableHttp { headers, .. } => {
            (SecretRefKind::Header, headers)
        }
    };
    for (key, value) in values.iter_mut().flatten() {
        if value_stays_literal(value) {
            continue;
        }
        let secret_ref = new_ref(name, kind, key);
        // A stored value is not expanded: a `${VAR:-text}` value, or one naming a variable set
        // here, stays as it is written.
        let expands = matches!(ValueClass::of(value), ValueClass::EnvFallback { .. })
            || variable_set_here(value).is_some();
        let (false, Some(secret_ref), Some(_), Some(dest)) =
            (expands, secret_ref, origin, dest.as_ref())
        else {
            // Claude's own file holds this value as text too; the import keeps it so.
            warn!(
                server = name,
                key = key.as_str(),
                "imported MCP value kept as text: it has a ${{VAR:-text}} fallback or names an \
                 environment variable set here, the server or value name cannot form a secret \
                 ref, or the server has no destination"
            );
            continue;
        };
        let written = Zeroizing::new(std::mem::replace(value, secret_ref.to_string()));
        staged.push(StagedValue {
            secret_ref,
            value: Zeroizing::new(literal_value(&written)),
            server: name.to_owned(),
            dest: dest.clone(),
        });
    }
}
