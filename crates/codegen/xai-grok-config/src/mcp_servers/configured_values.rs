//! What each env or header value of a server definition is, read before `${VAR}` expansion (see
//! [`ValueClass`]), so lists and status surfaces can describe a value without ever holding it.
//!
//! ```text
//! "secret:mcp.gh.env.TOKEN.3f9a1c07"  secret-ref  (value in the credential store)
//! "${GITHUB_TOKEN}" / "Bearer $TOKEN"  env-ref     (envVar = the first variable named)
//! "${TOKEN:-sk-live}"                  env-ref     (plaintext: the file holds the fallback)
//! "ghp_..." / "${HOME}/x"              literal     (plaintext: the file holds it)
//! ```

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use xai_acp_lib::acp;

use crate::mcp_servers::{
    McpServerSources, McpServerTransport, PluginMcpServers, SecretOrigin, SecretRef, SecretRefKind,
    ValueClass, WrittenTarget, config_toml, secret_dest, server_list,
};
use crate::{McpPreferencesFile, McpServerConfig, McpServerTransportConfig, McpSetupResolution};

/// How a configured env or header value is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfiguredValueKind {
    /// Text written in the file as it is.
    Literal,
    /// Expanded from the environment when the server starts: only variables after at most one
    /// auth scheme (`${VAR}`, `Bearer $VAR`), or a value with a `${VAR:-text}` fallback.
    EnvRef,
    /// A whole `secret:` ref to a value in the credential store.
    SecretRef,
}

impl ConfiguredValueKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ConfiguredValueKind::Literal => "literal",
            ConfiguredValueKind::EnvRef => "env-ref",
            ConfiguredValueKind::SecretRef => "secret-ref",
        }
    }
}

/// One env variable or header of a definition, described without its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfiguredValue {
    pub name: String,
    pub kind: ConfiguredValueKind,
    /// The first environment variable an env-ref value names.
    pub env_var: Option<String>,
    /// The ref a secret-ref value is.
    pub secret_ref: Option<SecretRef>,
    /// The file holds a non-empty literal, or an env-ref with `${VAR:-text}` fallback text: if it
    /// is a secret, it is on disk in plain text.
    pub plaintext: bool,
}

impl ConfiguredValue {
    /// Describe the configured `value` of `name`. The value itself is not kept.
    pub fn describe(name: &str, value: &str) -> ConfiguredValue {
        use ConfiguredValueKind::{EnvRef, Literal, SecretRef};
        let (kind, env_var, secret_ref, plaintext) = match ValueClass::of(value) {
            ValueClass::Empty => (Literal, None, None, false),
            ValueClass::SecretRef(secret_ref) => (SecretRef, None, Some(secret_ref), false),
            ValueClass::EnvRef { variable } => (EnvRef, Some(variable.to_owned()), None, false),
            ValueClass::EnvFallback { variable } => (EnvRef, Some(variable.to_owned()), None, true),
            ValueClass::Literal => (Literal, None, None, true),
        };
        ConfiguredValue {
            name: name.to_owned(),
            kind,
            env_var,
            secret_ref,
            plaintext,
        }
    }
}

impl McpServerConfig {
    /// The env (stdio) or header (HTTP) values of this definition, sorted by name, described from
    /// the values it holds. `bearer_token_env_var` adds the `Authorization` header it sends.
    pub fn configured_values(&self) -> Vec<ConfiguredValue> {
        let (values, bearer) = match &self.transport {
            McpServerTransportConfig::Stdio { env, .. } => (env, None),
            McpServerTransportConfig::StreamableHttp {
                headers,
                bearer_token_env_var,
                ..
            } => (headers, bearer_token_env_var.as_deref()),
        };
        let mut described: Vec<ConfiguredValue> = values
            .iter()
            .flatten()
            .map(|(name, value)| ConfiguredValue::describe(name, value))
            .collect();
        described.sort_by(|a, b| a.name.cmp(&b.name));
        if let Some(variable) = bearer {
            described.push(ConfiguredValue {
                name: "Authorization".to_owned(),
                kind: ConfiguredValueKind::EnvRef,
                env_var: Some(variable.to_owned()),
                secret_ref: None,
                plaintext: false,
            });
        }
        described
    }

    /// Which kind of ref this definition's values take: `env` for stdio, `header` for HTTP.
    pub fn value_ref_kind(&self) -> SecretRefKind {
        match &self.transport {
            McpServerTransportConfig::Stdio { .. } => SecretRefKind::Env,
            McpServerTransportConfig::StreamableHttp { .. } => SecretRefKind::Header,
        }
    }
}

/// The env and header values of each server in one `config.toml` file, as the file has them, of
/// every definition it holds (one the merge shadows too). An unreadable file has none.
fn written_toml_values(path: &Path) -> HashMap<String, HashMap<String, String>> {
    let Some(root) = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
    else {
        return HashMap::new();
    };
    let Some(servers) = root.get("mcp_servers").and_then(toml::Value::as_table) else {
        return HashMap::new();
    };
    servers
        .iter()
        .map(|(name, server)| {
            let values = ["env", "headers"]
                .into_iter()
                .filter_map(|field| server.get(field).and_then(toml::Value::as_table))
                .flatten()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
                .collect();
            (name.clone(), values)
        })
        .collect()
}

/// A definition's values, described, with what a stored value must be bound to for its refs to
/// resolve.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerValues {
    pub origin: SecretOrigin,
    /// Where the server sends its values; `None` when that is not known yet (setup needed), the
    /// URL names no host, or the command is a relative path.
    pub dest: Option<String>,
    /// `env` for stdio, `header` for HTTP.
    pub ref_kind: SecretRefKind,
    pub values: Vec<ConfiguredValue>,
    /// The command and args, or the URL, as configured.
    pub target: WrittenTarget,
}

/// The described values of every server definition the merge would see, by name, first
/// definition winning as in the merge (nearest project `config.toml`, user `config.toml`,
/// `plugins`, `~/.claude.json`, Cursor, `.mcp.json`). Disabled `config.toml` definitions are
/// included; definitions that need setup are described as configured.
pub fn configured_mcp_server_values(
    sources: &McpServerSources,
    plugins: &[PluginMcpServers],
) -> HashMap<String, McpServerValues> {
    server_list::UserMcpConfig::load().server_values(
        sources,
        plugins,
        xai_dirs::home_dir().as_deref(),
    )
}

/// How many env and header values the agent's own `config.toml` files (the user file and
/// `project_configs`) hold as non-empty literals; shadowed and disabled definitions count too, as
/// their values are on disk all the same.
pub fn own_config_plaintext_values(project_configs: &[PathBuf]) -> usize {
    let user = crate::grok_home().join(crate::USER_CONFIG_FILENAME);
    plaintext_values_in(
        std::iter::once(user.as_path()).chain(project_configs.iter().map(PathBuf::as_path)),
    )
}

fn plaintext_values_in<'a>(files: impl IntoIterator<Item = &'a Path>) -> usize {
    files
        .into_iter()
        .flat_map(|file| written_toml_values(file).into_values())
        .flat_map(HashMap::into_iter)
        .filter(|(name, value)| ConfiguredValue::describe(name, value).plaintext)
        .count()
}

impl server_list::UserMcpConfig {
    pub(crate) fn server_values(
        &self,
        sources: &McpServerSources,
        plugins: &[PluginMcpServers],
        home: Option<&Path>,
    ) -> HashMap<String, McpServerValues> {
        let mut described = HashMap::new();
        for (source, parsed) in
            config_toml::toml_mcp_server_layers(&self.effective_config, &sources.project_configs)
        {
            for (name, config) in parsed.servers {
                if described.contains_key(&name) {
                    continue;
                }
                let config = setup_resolved(&name, config, &self.preferences);
                let values = McpServerValues {
                    origin: SecretOrigin::from_source(&source),
                    dest: config.secret_dest(&name),
                    ref_kind: config.value_ref_kind(),
                    values: config.configured_values(),
                    target: config.written_target(),
                };
                described.insert(name, values);
            }
        }
        for resolution in
            server_list::non_toml_definitions(sources, plugins, &self.preferences, home)
        {
            let Some(server) = resolution.into_server() else {
                continue;
            };
            if described.contains_key(&server.name) {
                continue;
            }
            let ref_kind = match &server.transport {
                McpServerTransport::Stdio { .. } => SecretRefKind::Env,
                McpServerTransport::Http { .. } | McpServerTransport::Sse { .. } => {
                    SecretRefKind::Header
                }
            };
            let origin = SecretOrigin::from_source(&server.source);
            let values = server.configured_values.clone();
            let target = server.written_target.clone();
            let name = server.name.clone();
            let dest = secret_dest(&acp::McpServer::from(server));
            described.insert(
                name,
                McpServerValues {
                    origin,
                    dest,
                    ref_kind,
                    values,
                    target,
                },
            );
        }
        described
    }
}

fn setup_resolved(
    name: &str,
    config: McpServerConfig,
    preferences: &McpPreferencesFile,
) -> McpServerConfig {
    match config.resolve_setup(preferences.servers.get(name)) {
        McpSetupResolution::Resolved(resolved) => *resolved,
        McpSetupResolution::Required(_) | McpSetupResolution::Invalid(_) => config,
    }
}

#[cfg(test)]
#[path = "configured_values_tests.rs"]
mod tests;
