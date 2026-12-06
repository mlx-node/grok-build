use anyhow::Result;
use indexmap::IndexMap;
use std::path::PathBuf;
use toml::Value as TomlValue;
use toml::map::Map as TomlMap;
use xai_acp_lib::acp;
use xai_grok_agent::prompt::skills::SkillsConfig;
use xai_grok_tools::types::compat::{CompatConfig, CompatConfigToml};

use xai_grok_config::ClaudeImport;
use xai_grok_config::config_write::ConfigWriteLock;
pub(crate) use xai_grok_config::mcp_servers::{
    MCP_SCOPE_PROJECT, McpEnabledFilter, get_mcp_server_config, load_mcp_json_file,
    load_mcp_preferences, materialize_mcp_config, parse_mcp_servers_from_toml,
};
use xai_grok_config::mcp_servers::{
    MCP_SCOPE_USER, McpPreferencesLoad, McpServerSources, load_cursor_mcp_servers_as_configs,
    load_mcp_preferences_from, mcp_preferences_path,
};
pub use xai_grok_config_types::{McpConfig, RelaySyncConfig};
pub use xai_grok_config_types::{
    McpJsonOAuthBlock, McpPreferenceSource, McpPreferencesFile, McpServerConfig,
    McpServerConfigProblem, McpServerPreferences, McpServerProblemSeverity,
    McpServerTransportConfig, McpSetupConfig, McpSetupDerivedValue, McpSetupField,
    McpSetupFieldType, McpSetupOption, McpSetupResolution,
};
pub use xai_grok_config_types::{
    PatternMode, PermissionConfig, PermissionRule, RuleAction, ToolFilter,
};
pub use xai_grok_mcp::oauth_config::{McpOAuthConfig, McpOAuthConfigMap};
pub use xai_grok_workspace::project_config::{
    MCP_JSON_FILENAME, find_mcp_json_files, mcp_json_candidate_paths,
};

#[derive(Debug, Clone, Default)]
pub struct Config {
    pub cli: crate::agent::config::CliConfig,
    pub models: crate::agent::config::ModelsConfig,
    pub ui: crate::agent::config::UiConfig,
    pub harness: crate::agent::config::HarnessConfig,
    pub skills: SkillsConfig,
    /// Round-tripped so the pager preserves per-vendor toggles when persisting other settings.
    pub compat: CompatConfigToml,
    /// From `[endpoints]`.
    pub management_api_key: Option<String>,
    pub permission: Option<PermissionConfig>,
    pub diagnostics: crate::agent::config::DiagnosticsConfig,
    /// Round-tripped through `merge_section` so pager setters can persist session fields.
    pub session: crate::agent::config::SessionConfig,
    /// `[toolset.ask_user_question]` sub-table, the only `[toolset]` piece the settings modal writes.
    /// The rest of `[toolset]` never round-trips (it carries runtime-only structs whose defaults must not hit disk).
    pub ask_user_question: crate::tools::config::AskUserQuestionToolConfig,
    pub privacy: PrivacyConfig,
    pub consent: super::consent::ConsentConfig,
    pub telemetry: TelemetryPersistConfig,
    pub features: FeaturesPersistConfig,
}

/// Unmodeled keys under `[telemetry]` are preserved by the deep merge in `save_config_locked`.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct TelemetryPersistConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_upload: Option<bool>,
}

/// Unmodeled keys under `[features]` are preserved by the deep merge in `save_config_locked`.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct FeaturesPersistConfig {}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct PrivacyConfig {
    /// RFC 3339 UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privacy_banner_acked: Option<String>,
}

pub(crate) fn get_mcp_server_config_with_project(
    name: &str,
    cwd: &std::path::Path,
) -> Option<McpServerConfig> {
    xai_grok_config::mcp_servers::get_mcp_server_config_with_project(
        name,
        &crate::config::find_project_configs(cwd),
    )
}

pub(crate) fn mcp_server_scope(name: &str, cwd: &std::path::Path) -> &'static str {
    xai_grok_config::mcp_servers::mcp_server_scope(name, &crate::config::find_project_configs(cwd))
}

pub(crate) fn load_mcp_servers_with_oauth(
    cwd: &std::path::Path,
    compat: &CompatConfig,
) -> (Vec<acp::McpServer>, McpOAuthConfigMap) {
    xai_grok_config::mcp_servers::load_mcp_servers_with_oauth(&mcp_server_sources(
        cwd,
        compat,
        "load_mcp_servers_with_oauth",
    ))
}

pub fn load_mcp_servers(cwd: &std::path::Path, compat: &CompatConfig) -> Vec<acp::McpServer> {
    xai_grok_config::mcp_servers::load_mcp_servers(&mcp_server_sources(
        cwd,
        compat,
        "load_mcp_servers",
    ))
}

/// The env and header values of the definitions [`load_mcp_servers`] reads (and of disabled
/// `config.toml` ones), plus those of `plugin_registry`'s active plugins, by name, described from
/// the config as written and never holding a value. A plugin's server wins its name over
/// `.mcp.json` and the other tools' files, as it does in a session.
pub fn configured_mcp_server_values(
    cwd: &std::path::Path,
    compat: &CompatConfig,
    plugin_registry: Option<&xai_grok_agent::plugins::PluginRegistry>,
) -> std::collections::HashMap<String, xai_grok_config::mcp_servers::McpServerValues> {
    xai_grok_config::mcp_servers::configured_mcp_server_values(
        &mcp_server_sources(cwd, compat, "configured_mcp_server_values"),
        &crate::session::managed_mcp::plugin_mcp_servers(plugin_registry),
    )
}

/// As [`configured_mcp_server_values`], for the `config.toml` definitions only (user and the
/// project files of `cwd`).
pub fn configured_toml_mcp_server_values(
    cwd: &std::path::Path,
) -> std::collections::HashMap<String, xai_grok_config::mcp_servers::McpServerValues> {
    let mut compat = CompatConfig::default();
    compat.claude.mcps = false;
    compat.cursor.mcps = false;
    xai_grok_config::mcp_servers::configured_mcp_server_values(
        &McpServerSources {
            cwd: cwd.to_path_buf(),
            project_configs: crate::config::find_project_configs(cwd),
            mcp_json_files: Vec::new(),
            compat,
            claude_import: ClaudeImport::Imported,
        },
        &[],
    )
}

/// How many secret values the user `config.toml` and the project `config.toml` files of `cwd`
/// hold as written text: MCP values, and the model API keys of the user `config.toml`.
pub fn own_config_plaintext_values(cwd: &std::path::Path) -> usize {
    xai_grok_config::mcp_servers::own_config_plaintext_values(&crate::config::find_project_configs(
        cwd,
    )) + xai_grok_config::model_keys::plaintext_api_keys(&user_config_path())
}

pub(crate) fn mcp_server_sources(
    cwd: &std::path::Path,
    compat: &CompatConfig,
    caller: &'static str,
) -> McpServerSources {
    McpServerSources {
        cwd: cwd.to_path_buf(),
        project_configs: crate::config::find_project_configs(cwd),
        mcp_json_files: find_mcp_json_files(cwd),
        compat: *compat,
        claude_import: claude_import(caller),
    }
}

pub(crate) fn load_mcp_servers_toml_only(cwd: &std::path::Path) -> Vec<acp::McpServer> {
    xai_grok_config::mcp_servers::load_mcp_servers_toml_only(&crate::config::find_project_configs(
        cwd,
    ))
}

pub(crate) fn load_mcp_json_servers(cwd: &std::path::Path) -> Vec<acp::McpServer> {
    xai_grok_config::mcp_servers::load_mcp_json_servers(
        &find_mcp_json_files(cwd),
        claude_import("load_mcp_json_servers"),
    )
}

pub(crate) async fn save_mcp_preferences(prefs: &McpPreferencesFile) -> Result<()> {
    save_mcp_preferences_to(&mcp_preferences_path(), prefs).await
}

pub(crate) async fn save_mcp_preferences_to(
    path: &std::path::Path,
    prefs: &McpPreferencesFile,
) -> Result<()> {
    if matches!(load_mcp_preferences_from(path), McpPreferencesLoad::Corrupt) {
        anyhow::bail!(
            "refusing to overwrite unreadable MCP preferences at {}",
            path.display()
        );
    }
    let json = serde_json::to_string_pretty(prefs)?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    // Setup values may hold secrets: owner-only from creation.
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        xai_grok_config::fs_atomic::write_user_file_atomically(&path, &json, Some(0o600))
    })
    .await?
    .map_err(|e| anyhow::anyhow!("failed to write mcp preferences: {e}"))?;
    Ok(())
}

pub(crate) async fn restore_mcp_preference_server(
    server_name: &str,
    previous: Option<McpServerPreferences>,
) -> Result<()> {
    let load = load_mcp_preferences();
    if !load.is_writable() {
        // Error, not Ok: the caller's "no state left behind" contract failed
        // and it must at least log that the saved values were kept.
        anyhow::bail!("MCP preferences file is unwritable; saved setup values were not restored");
    }
    let mut prefs = load.file();
    match previous {
        Some(entry) => {
            prefs.servers.insert(server_name.to_string(), entry);
        }
        None => {
            prefs.servers.remove(server_name);
        }
    }
    save_mcp_preferences(&prefs).await
}

#[derive(Debug, Clone)]
pub struct McpSetupServerEntry {
    pub name: String,
    pub config: McpServerConfig,
    pub source: McpPreferenceSource,
}

pub(crate) fn plugin_mcp_servers(
    plugin: &xai_grok_agent::plugins::LoadedPlugin,
) -> xai_grok_config::mcp_servers::PluginMcpServers {
    xai_grok_config::mcp_servers::PluginMcpServers {
        plugin_name: plugin.name.clone(),
        id: plugin.id.to_string(),
        root: plugin.root.clone(),
        data_dir: plugin.data_dir(),
        scope: xai_grok_config::mcp_servers::McpServerScope::from(plugin.scope),
        mcp_config_path: plugin.mcp_config_path.clone(),
        inline_mcp_servers: plugin.inline_mcp_servers.clone(),
    }
}

/// User and project TOML include `enabled = false` so Space-disabled setup servers stay visible.
/// Other sources skip `enabled = false` because Space cannot unstick those flags.
pub(crate) fn collect_mcp_setup_configs(
    cwd: &std::path::Path,
    plugin_registry: Option<&xai_grok_agent::plugins::PluginRegistry>,
    compat: &CompatConfig,
) -> IndexMap<String, McpSetupServerEntry> {
    let mut result = IndexMap::new();
    for (name, (config, scope)) in load_mcp_server_configs_with_project(cwd) {
        if config.setup.is_none() {
            continue;
        }
        result.insert(
            name.clone(),
            McpSetupServerEntry {
                name,
                config,
                source: McpPreferenceSource {
                    kind: "config".to_string(),
                    plugin: None,
                    scope: Some(scope.to_string()),
                },
            },
        );
    }

    let claude_import = claude_import("collect_mcp_setup_configs");
    if claude_import == ClaudeImport::NotImported {
        insert_compat_setup_configs(
            &mut result,
            xai_grok_config::mcp_servers::load_claude_json_mcp_servers_as_configs(
                cwd,
                compat,
                claude_import,
            ),
            MCP_SCOPE_USER,
        );
        insert_compat_setup_configs(
            &mut result,
            load_cursor_mcp_servers_as_configs(cwd, compat),
            MCP_SCOPE_USER,
        );
        insert_compat_setup_configs(
            &mut result,
            xai_grok_config::mcp_servers::load_mcp_json_servers_as_configs(
                &find_mcp_json_files(cwd),
                claude_import,
            ),
            MCP_SCOPE_PROJECT,
        );
    }

    if let Some(registry) = plugin_registry {
        let toml_claimed_names = all_toml_mcp_server_names(cwd);
        for plugin in registry.active_plugins() {
            let plugin_configs = xai_grok_config::mcp_servers::plugin_setup_server_configs(
                &plugin_mcp_servers(plugin),
            );
            for (name, config) in plugin_configs {
                if toml_claimed_names.contains(&name) || !config.enabled || config.setup.is_none() {
                    continue;
                }
                result.entry(name.clone()).or_insert(McpSetupServerEntry {
                    name,
                    config,
                    source: McpPreferenceSource {
                        kind: "plugin".to_string(),
                        plugin: Some(plugin.name.clone()),
                        scope: None,
                    },
                });
            }
        }
    }
    result
}

fn insert_compat_setup_configs(
    result: &mut IndexMap<String, McpSetupServerEntry>,
    configs: IndexMap<String, McpServerConfig>,
    scope: &'static str,
) {
    for (name, config) in configs {
        if !config.enabled || config.setup.is_none() {
            continue;
        }
        result.entry(name.clone()).or_insert(McpSetupServerEntry {
            name,
            config,
            source: McpPreferenceSource {
                kind: "config".to_string(),
                plugin: None,
                scope: Some(scope.to_string()),
            },
        });
    }
}

fn claude_import(caller: &'static str) -> ClaudeImport {
    ClaudeImport::from_marker(crate::claude_import::is_claude_import_marked_with_log(
        caller,
    ))
}

pub const MANAGED_GATEWAY_DISABLED_CONNECTORS_KEY: &str = "__managed_gateway_connectors";

/// Uses a dedicated top-level section (not `[mcp_servers]`) to avoid creating incomplete server entries that fail to deserialize for managed servers.
pub(crate) async fn save_mcp_disabled_tools(
    server_name: &str,
    disabled_tools: &[String],
) -> Result<()> {
    let name = server_name.to_string();
    let disabled_tools = disabled_tools.to_vec();
    rmw_mcp_toml(
        &config_path(),
        McpMissing::EmptyTable,
        false,
        move |table| {
            let section = table
                .entry("disabled_mcp_tools")
                .or_insert_with(|| TomlValue::Table(TomlMap::new()))
                .as_table_mut()
                .ok_or_else(|| anyhow::anyhow!("disabled_mcp_tools is not a table"))?;

            if disabled_tools.is_empty() {
                section.remove(&name);
                if section.is_empty() {
                    table.remove("disabled_mcp_tools");
                }
            } else {
                let arr = disabled_tools
                    .iter()
                    .map(|s| TomlValue::String(s.clone()))
                    .collect();
                section.insert(name, TomlValue::Array(arr));
            }
            Ok(true)
        },
    )
    .await?;
    Ok(())
}

/// On enable, if the project unstick fails after a successful user-tier write, this rolls back whatever was already written and returns the error.
pub async fn save_mcp_server_enabled_in(
    server_name: &str,
    enabled: bool,
    cwd: &std::path::Path,
) -> Result<Vec<PathBuf>> {
    let mut modified = Vec::new();

    let user_path = config_path();
    let name = server_name.to_string();
    if write_toml_table_if_changed(&user_path, move |table| {
        apply_mcp_server_enabled(table, &name, enabled);
    })
    .await?
    {
        modified.push(user_path);
    }

    // Disable is personal (user `disabled_mcp_servers`) and must not dirty shared files
    if enabled && let Some(path) = nearest_project_mcp_definition(cwd, server_name) {
        match clear_sticky_project_disabled_at(&path, server_name).await {
            Ok(true) => modified.push(path),
            Ok(false) => {}
            Err(e) => {
                if let Err(re) =
                    restore_mcp_server_enabled_after_enable(server_name, &modified).await
                {
                    tracing::warn!(
                        server = server_name,
                        error = %re,
                        "failed to roll back partial enable after project unstick error"
                    );
                }
                return Err(e);
            }
        }
    }

    Ok(modified)
}

pub(crate) async fn save_user_mcp_server_enabled(server_name: &str, enabled: bool) -> Result<()> {
    let name = server_name.to_string();
    write_toml_table_if_changed(&config_path(), move |table| {
        apply_mcp_server_enabled(table, &name, enabled);
    })
    .await
    .map(|_| ())
}

/// Restores an equivalent disabled state, not necessarily the original encoding: a server disabled only
/// by a sticky project field may pick up a personal `disabled_mcp_servers` entry.
pub(crate) async fn restore_mcp_server_enabled_after_enable(
    server_name: &str,
    modified_paths: &[PathBuf],
) -> Result<()> {
    let user_path = config_path();
    for path in modified_paths {
        if path == user_path.as_path() {
            save_user_mcp_server_enabled(server_name, false).await?;
        } else {
            set_sticky_project_disabled_at(path, server_name).await?;
        }
    }
    Ok(())
}

/// `find_project_configs` lists the cwd last, and the nearest definition wins.
fn nearest_project_mcp_definition(cwd: &std::path::Path, server_name: &str) -> Option<PathBuf> {
    crate::config::find_project_configs(cwd)
        .into_iter()
        .rev()
        .find(|path| mcp_server_defined_at(path, server_name))
}

fn is_user_config_path(path: &std::path::Path) -> bool {
    path == config_path().as_path()
}

#[derive(Clone, Copy)]
enum McpMissing {
    EmptyTable,
    Skip,
}

fn parse_mcp_root(path: &std::path::Path, original: &str) -> Result<TomlValue> {
    super::persist::parse_existing_config_toml(original).map_err(|parse_err| {
        anyhow::anyhow!(
            "refusing to overwrite unparseable {}: {}; fix the syntax before retrying",
            path.display(),
            parse_err
        )
    })
}

/// Writes the edited config; `Ok` means it is on disk.
type Publish<'a> = Box<dyn FnOnce() -> Result<()> + 'a>;

/// Runs the publish of one config edit. A commit may do work around it (under the same config
/// lock) and must call it exactly once to write the edit.
trait McpCommit: FnOnce(Publish<'_>) -> Result<()> + Send + 'static {}
impl<F: FnOnce(Publish<'_>) -> Result<()> + Send + 'static> McpCommit for F {}

fn publish_only(publish: Publish<'_>) -> Result<()> {
    publish()
}

fn apply_mcp_rmw(
    path: &std::path::Path,
    original: &str,
    f: impl FnOnce(&mut TomlMap<String, TomlValue>) -> Result<bool>,
    skip_if_unchanged: bool,
    publish: impl FnOnce(&str) -> std::io::Result<()>,
    commit: impl McpCommit,
) -> Result<bool> {
    let mut root = parse_mcp_root(path, original)?;
    let before = toml::to_string_pretty(&root)?;
    let table = root
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("config root is not a table"))?;
    if !f(table)? {
        return Ok(false);
    }
    let toml_str = toml::to_string_pretty(&root)?;
    if skip_if_unchanged && before == toml_str {
        return Ok(false);
    }
    commit(Box::new(|| {
        publish(&toml_str).map_err(|e| anyhow::anyhow!("failed to write {}: {e}", path.display()))
    }))?;
    Ok(true)
}

fn rmw_mcp_toml_user(
    lock: &ConfigWriteLock,
    path: &std::path::Path,
    f: impl FnOnce(&mut TomlMap<String, TomlValue>) -> Result<bool>,
    skip_if_unchanged: bool,
    commit: impl McpCommit,
) -> Result<bool> {
    let (dest, original) = super::persist::read_follow_bound(path)
        .map_err(|e| anyhow::anyhow!("failed to read {}: {e}", path.display()))?;
    apply_mcp_rmw(
        path,
        &original,
        f,
        skip_if_unchanged,
        |s| super::persist::atomic_write_follow_bound(lock, path, &dest, s),
        commit,
    )
}

fn rmw_mcp_toml_project(
    lock: &ConfigWriteLock,
    path: &std::path::Path,
    missing: McpMissing,
    f: impl FnOnce(&mut TomlMap<String, TomlValue>) -> Result<bool>,
    skip_if_unchanged: bool,
    commit: impl McpCommit,
) -> Result<bool> {
    let dest = xai_grok_config::config_write::bind_config(
        path,
        xai_grok_config::config_write::ConfigLeaf::Replace,
    )
    .map_err(|e| anyhow::anyhow!("failed to read {}: {e}", path.display()))?;
    let original = match std::fs::read_to_string(dest.as_path()) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match missing {
            McpMissing::Skip => return Ok(false),
            McpMissing::EmptyTable => String::new(),
        },
        Err(e) => {
            return Err(anyhow::anyhow!("failed to read {}: {e}", path.display()));
        }
    };
    apply_mcp_rmw(
        path,
        &original,
        f,
        skip_if_unchanged,
        |s| lock.publish_to(path, &dest, s),
        commit,
    )
}

async fn rmw_mcp_toml(
    path: &std::path::Path,
    missing: McpMissing,
    skip_if_unchanged: bool,
    f: impl FnOnce(&mut TomlMap<String, TomlValue>) -> Result<bool> + Send + 'static,
) -> Result<bool> {
    rmw_mcp_toml_committing(path, missing, skip_if_unchanged, f, publish_only).await
}

/// [`rmw_mcp_toml`] with `commit` around the publish.
async fn rmw_mcp_toml_committing(
    path: &std::path::Path,
    missing: McpMissing,
    skip_if_unchanged: bool,
    f: impl FnOnce(&mut TomlMap<String, TomlValue>) -> Result<bool> + Send + 'static,
    commit: impl McpCommit,
) -> Result<bool> {
    let is_user = is_user_config_path(path);
    let path = path.to_path_buf();
    let guard = super::persist::lock_config_writes().await?;
    guard
        .run_blocking(move |lock| {
            if is_user {
                rmw_mcp_toml_user(lock, &path, f, skip_if_unchanged, commit)
            } else {
                rmw_mcp_toml_project(lock, &path, missing, f, skip_if_unchanged, commit)
            }
        })
        .await
        .map_err(|e| anyhow::anyhow!("config write task failed: {e}"))?
}

/// Production MCP saves go through [`rmw_mcp_toml`]; this remains for the
/// follow-symlink regression that pins the one-shot path.
#[cfg(test)]
async fn persist_mcp_toml(path: &std::path::Path, toml_str: &str) -> Result<()> {
    let is_user = is_user_config_path(path);
    let path = path.to_path_buf();
    let toml_str = toml_str.to_string();
    let guard = super::persist::lock_config_writes().await?;
    guard
        .run_blocking(move |lock| {
            if is_user {
                super::persist::atomic_write_string(lock, &path, &toml_str)
            } else {
                super::persist::atomic_replace_string(lock, &path, &toml_str)
            }
            .map_err(|e| anyhow::anyhow!("failed to write {}: {e}", path.display()))
        })
        .await
        .map_err(|e| anyhow::anyhow!("config write task failed: {e}"))?
}

async fn write_toml_table_if_changed(
    path: &std::path::Path,
    f: impl FnOnce(&mut TomlMap<String, TomlValue>) + Send + 'static,
) -> Result<bool> {
    let missing = if is_user_config_path(path) {
        McpMissing::EmptyTable
    } else {
        McpMissing::Skip
    };
    rmw_mcp_toml(path, missing, true, move |table| {
        f(table);
        Ok(true)
    })
    .await
}

/// Uses `toml_edit` so the shared project file keeps its comments and layout.
async fn clear_sticky_project_disabled_at(
    path: &std::path::Path,
    server_name: &str,
) -> Result<bool> {
    set_project_server_enabled_field(path, server_name, false, true).await
}

async fn set_sticky_project_disabled_at(path: &std::path::Path, server_name: &str) -> Result<bool> {
    set_project_server_enabled_field(path, server_name, true, false).await
}

/// Flip `[mcp_servers.<name>].enabled` from `from` to `to` in a project file, under the config
/// lock. A missing file, entry, or a field that is not `from` leaves the file as it is.
async fn set_project_server_enabled_field(
    path: &std::path::Path,
    server_name: &str,
    from: bool,
    to: bool,
) -> Result<bool> {
    let path = path.to_path_buf();
    let server_name = server_name.to_owned();
    let guard = super::persist::lock_config_writes().await?;
    guard
        .run_blocking(move |lock| {
            let (dest, original) = xai_grok_config::config_write::read_config(
                &path,
                xai_grok_config::config_write::ConfigLeaf::Replace,
            )
            .map_err(|e| anyhow::anyhow!("failed to read {}: {e}", path.display()))?;
            if original.is_empty() {
                return Ok(false);
            }
            let mut doc = xai_grok_config::toml_de::parse_document(&original).map_err(|e| {
                anyhow::anyhow!("refusing to rewrite unparseable {}: {e}", path.display())
            })?;
            let Some(server_table) = doc
                .get_mut("mcp_servers")
                .and_then(|item| item.as_table_like_mut())
                .and_then(|servers| servers.get_mut(&server_name))
                .and_then(|entry| entry.as_table_like_mut())
            else {
                return Ok(false);
            };
            if server_table.get("enabled").and_then(|v| v.as_bool()) != Some(from) {
                return Ok(false);
            }
            server_table.insert("enabled", toml_edit::value(to));
            let updated = doc.to_string();
            if updated == original {
                return Ok(false);
            }
            lock.publish_to(&path, &dest, &updated)
                .map_err(|e| anyhow::anyhow!("failed to write {}: {e}", path.display()))?;
            Ok(true)
        })
        .await
        .map_err(|e| anyhow::anyhow!("config write task failed: {e}"))?
}

fn apply_mcp_server_enabled(
    table: &mut TomlMap<String, TomlValue>,
    server_name: &str,
    enabled: bool,
) {
    let mut disabled_list: Vec<String> = table
        .get("disabled_mcp_servers")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();

    if enabled {
        disabled_list.retain(|n| n != server_name);
    } else if !disabled_list.contains(&server_name.to_string()) {
        disabled_list.push(server_name.to_string());
    }

    if disabled_list.is_empty() {
        table.remove("disabled_mcp_servers");
    } else {
        let arr = disabled_list
            .iter()
            .map(|s| TomlValue::String(s.clone()))
            .collect();
        table.insert("disabled_mcp_servers".to_string(), TomlValue::Array(arr));
    }

    set_mcp_server_enabled_field(table, server_name, enabled);
}

fn set_mcp_server_enabled_field(
    table: &mut TomlMap<String, TomlValue>,
    server_name: &str,
    enabled: bool,
) {
    if let Some(servers) = table.get_mut("mcp_servers").and_then(|v| v.as_table_mut())
        && let Some(entry) = servers.get_mut(server_name)
        && let Some(server_table) = entry.as_table_mut()
    {
        server_table.insert("enabled".to_string(), TomlValue::Boolean(enabled));
    }
}

#[path = "mcp_upsert.rs"]
mod upsert;
pub use upsert::{McpServerUpsert, McpUpsertError, McpValueEdit, upsert_mcp_server_at};

#[path = "mcp_migrate.rs"]
mod migrate;
pub use migrate::{
    McpMigrateSkip, McpSecretsMigration, McpValueName, mcp_server_names_at, migrate_mcp_secrets_at,
    plaintext_values_warning,
};

/// [`upsert_mcp_server_at`] on the user config.
pub(crate) async fn upsert_mcp_server(
    server_name: &str,
    upsert: McpServerUpsert,
) -> Result<McpServerConfig, McpUpsertError> {
    upsert_mcp_server_at(&config_path(), server_name, upsert).await
}

/// [`delete_mcp_server_config_at`] on the user config.
pub(crate) async fn delete_mcp_server_config(
    server_name: &str,
    cwd: &std::path::Path,
    plugins: Option<&xai_grok_agent::plugins::PluginRegistry>,
) -> Result<McpServerDeletion> {
    delete_mcp_server_config_at(&config_path(), server_name, cwd, plugins).await
}

/// What [`delete_mcp_server_config_at`] did to a config file and the credential store.
#[derive(Debug)]
pub enum McpServerDeletion {
    /// The file defines no server by that name; nothing changed.
    NotFound,
    /// The server and its sign-in are removed.
    Removed,
    /// The server is removed from the file, but the store write failed and its sign-in is
    /// still stored. The error says so; a running session must still stop the server.
    SignInsKept(anyhow::Error),
}

/// The server's OAuth sign-in is removed under the credential store lock, around the config
/// write: the config is published with the store read and locked, and the sign-in is dropped
/// only once it is written. Then the stored secret values its entry referred to are dropped,
/// unless another entry of the file still refers to them or they belong to another config file
/// (a copied ref). When the store cannot be read the config is left as it was; when the
/// config cannot be written the sign-in stays.
///
/// A sign-in is keyed by server name and URL for the whole agent home. Only the one of the removed
/// entry's own URL goes, and only while no other definition that `cwd` reads has that name and URL
/// (another scope's `config.toml`, `.mcp.json` or another tool's file, one of the active `plugins`):
/// it still signs in with it. `plugins` is the caller's registry, never loaded here: loading one
/// records a folder-trust verdict for `cwd` that ignores the agent's remote settings.
pub async fn delete_mcp_server_config_at(
    path: &std::path::Path,
    server_name: &str,
    cwd: &std::path::Path,
    plugins: Option<&xai_grok_agent::plugins::PluginRegistry>,
) -> Result<McpServerDeletion> {
    use xai_grok_mcp::credentials::remove_sign_in_with;

    let name = server_name.to_string();
    let other_tools = {
        let (cwd, name) = (cwd.to_path_buf(), name.clone());
        let plugins = crate::session::managed_mcp::plugin_mcp_servers(plugins);
        tokio::task::spawn_blocking(move || other_sources_definition_urls(&cwd, &name, &plugins))
            .await?
    };
    let project_configs_of = cwd.to_path_buf();
    let removal = name.clone();
    let removed_url = std::sync::Arc::new(std::sync::Mutex::new(None::<url::Url>));
    let removed_url_by_edit = removed_url.clone();
    let kept = std::sync::Arc::new(std::sync::Mutex::new(None));
    let kept_by_commit = kept.clone();
    let removed_ids = std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
    let removed_ids_by_edit = removed_ids.clone();
    let written = path.to_path_buf();
    let commit = move |publish: Publish<'_>| {
        let url = removed_url
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        // Asked after the publish: the TOML files no longer hold the removed entry.
        let still_used = |url: &url::Url| {
            xai_grok_config::mcp_servers::toml_definition_urls(
                &removal,
                &crate::config::find_project_configs(&project_configs_of),
            )
            .iter()
            .chain(&other_tools)
            .any(|other| url::Url::parse(other).is_ok_and(|other| &other == url))
        };
        commit_sign_in_removal(
            remove_sign_in_with(&removal, url.as_ref(), publish, still_used),
            &removal,
            &kept_by_commit,
            &removed_ids,
            &written,
        )
    };
    let edit = move |table: &mut TomlMap<String, TomlValue>| {
        let Some(removed) = table
            .get_mut("mcp_servers")
            .and_then(|v| v.as_table_mut())
            .and_then(|servers| servers.remove(&name))
        else {
            return Ok(false);
        };
        *removed_url_by_edit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            xai_grok_config::mcp_servers::toml_entry_url(&name, &removed)
                .and_then(|url| url::Url::parse(&url).ok());
        *removed_ids_by_edit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            upsert::entry_ref_ids(Some(&removed));

        if table
            .get("mcp_servers")
            .and_then(|v| v.as_table())
            .is_some_and(|t| t.is_empty())
        {
            table.remove("mcp_servers");
        }

        if let Some(arr) = table
            .get_mut("disabled_mcp_servers")
            .and_then(|v| v.as_array_mut())
        {
            arr.retain(|v| v.as_str() != Some(name.as_str()));
            if arr.is_empty() {
                table.remove("disabled_mcp_servers");
            }
        }

        if let Some(section) = table
            .get_mut("disabled_mcp_tools")
            .and_then(|v| v.as_table_mut())
        {
            section.remove(&name);
            if section.is_empty() {
                table.remove("disabled_mcp_tools");
            }
        }

        Ok(true)
    };
    if !rmw_mcp_toml_committing(path, McpMissing::Skip, false, edit, commit).await? {
        return Ok(McpServerDeletion::NotFound);
    }
    let kept = kept
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    Ok(kept.map_or(McpServerDeletion::Removed, McpServerDeletion::SignInsKept))
}

/// The end of a delete's commit: on success the stored secret values the removed entry referred
/// to go too; a sign-in the store write could not remove is kept for the caller to report.
fn commit_sign_in_removal(
    removal: Result<bool, xai_grok_mcp::credentials::SignInRemovalError<anyhow::Error>>,
    server_name: &str,
    kept: &std::sync::Mutex<Option<anyhow::Error>>,
    removed_ids: &std::sync::Mutex<std::collections::BTreeSet<String>>,
    written: &std::path::Path,
) -> Result<()> {
    use xai_grok_mcp::credentials::SignInRemovalError;

    match removal {
        Ok(_) => {
            let ids = std::mem::take(
                &mut *removed_ids
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            if !ids.is_empty()
                && let Some(store) = upsert::open_store_for_cleanup()
            {
                upsert::drop_unused_values(&store, written, ids);
            }
            Ok(())
        }
        Err(SignInRemovalError::NotRemoved(e)) => Err(anyhow::anyhow!(
            "MCP server '{server_name}' was not removed because its sign-in could not be \
             removed: {e}"
        )),
        Err(SignInRemovalError::Commit(e)) => Err(e),
        Err(SignInRemovalError::Kept(e)) => {
            *kept
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(anyhow::anyhow!(
                "MCP server '{server_name}' was removed, but its sign-in could not be removed: \
                 {e}. Remove it later with `mlx agent mcp remove {server_name} \
                 --leftover-sign-ins`"
            ));
            Ok(())
        }
    }
}

/// The URL of each definition of `name` that `cwd` reads outside the TOML config files (`plugins`,
/// `.mcp.json`, other tools' files), each source on its own and every compat source on: the
/// sources `mlx agent mcp remove --leftover-sign-ins` checks.
fn other_sources_definition_urls(
    cwd: &std::path::Path,
    name: &str,
    plugins: &[xai_grok_config::mcp_servers::PluginMcpServers],
) -> Vec<String> {
    xai_grok_config::mcp_servers::non_toml_definition_urls(
        name,
        &mcp_server_sources(cwd, &CompatConfig::default(), "delete_mcp_server_config_at"),
        plugins,
    )
}

/// Remove the sign-ins of `server_name` that an earlier delete left in the store (its config write
/// landed, its store write failed). Only for a name that no config defines any more; the store
/// keys carry no scope. Returns the URLs of the removed sign-ins.
pub async fn remove_leftover_sign_ins(server_name: &str) -> Result<Vec<String>> {
    let name = server_name.to_string();
    let removed = tokio::task::spawn_blocking(move || {
        xai_grok_mcp::credentials::remove_leftover_sign_ins(&name)
    })
    .await??;
    Ok(removed)
}

pub(crate) fn get_all_mcp_disabled_tools(
    _cwd: &std::path::Path,
) -> std::collections::HashMap<String, std::collections::HashSet<String>> {
    xai_grok_config::mcp_servers::get_all_mcp_disabled_tools()
}

pub fn load_mcp_server_configs_with_project(
    cwd: &std::path::Path,
) -> IndexMap<String, (McpServerConfig, &'static str)> {
    xai_grok_config::mcp_servers::load_mcp_server_configs_with_project(
        &crate::config::find_project_configs(cwd),
    )
}

pub(crate) fn load_mcp_server_problems_with_project(
    cwd: &std::path::Path,
) -> Vec<McpServerConfigProblem> {
    xai_grok_config::mcp_servers::load_mcp_server_problems_with_project(
        &crate::config::find_project_configs(cwd),
    )
}

/// Excludes gateway connectors (`managed_gateway:…`), which the `/mcps` Space disables through
/// `disabled_mcp_tools.__managed_gateway_connectors`. A `grok_com_*` name is known only when a
/// definition declares it, not by its prefix.
pub fn cli_known_mcp_server_names(cwd: &std::path::Path) -> std::collections::HashSet<String> {
    let mut names = disabled_mcp_server_names(cwd);
    // The merge drops setup-required and invalid entries, which `mcp list` still shows
    names.extend(all_toml_mcp_server_names(cwd));

    let registry = load_cli_plugin_registry(cwd);
    let compat = CompatConfig::default();
    for (server, _) in crate::session::managed_mcp::merge_managed_mcp_servers_sourced(
        cwd,
        Some(&registry),
        &compat,
    ) {
        let name = crate::session::managed_mcp::mcp_server_name(&server);
        if !name.is_empty() {
            names.insert(name.to_string());
        }
    }
    names
}

pub fn disabled_mcp_server_names(cwd: &std::path::Path) -> std::collections::HashSet<String> {
    xai_grok_config::mcp_servers::disabled_mcp_server_names(&crate::config::find_project_configs(
        cwd,
    ))
}

pub(crate) fn all_toml_mcp_server_names(
    cwd: &std::path::Path,
) -> std::collections::HashSet<String> {
    xai_grok_config::mcp_servers::all_toml_mcp_server_names(&crate::config::find_project_configs(
        cwd,
    ))
}

/// Resolves the same cwd-effective `[plugins]` table as session startup, so trusted project plugins are included.
pub fn load_cli_plugin_registry(cwd: &std::path::Path) -> xai_grok_agent::plugins::PluginRegistry {
    let trust_store = xai_grok_agent::plugins::TrustStore::load();
    // Resolve/record the folder-trust verdict first: the effective-plugins resolve below gates project [plugins].paths on it
    let project_trusted = crate::agent::folder_trust::resolve_and_record(cwd, None, false);
    let mut plugin_config = xai_grok_workspace::plugins::resolve_effective_plugins_config(
        xai_grok_workspace::plugins::PluginConfigInputs {
            effective_config: crate::config::load_effective_config().ok().as_ref(),
            home: xai_dirs::home_dir().as_deref(),
            grok_home: xai_grok_config::user_grok_home().as_deref(),
            cwd,
            trust: xai_grok_hooks::trust::Trust::from_verdict(project_trusted),
            claude_import: crate::claude_import::import_marker(),
            compat_env: &xai_grok_config::compat::CompatEnv::from_process(),
        },
    );
    let discovered = xai_grok_agent::plugins::discover_plugins(
        Some(cwd),
        &plugin_config,
        &trust_store,
        project_trusted,
    );
    plugin_config.populate_plugin_lists(&discovered);
    xai_grok_agent::plugins::PluginRegistry::from_discovered(
        discovered,
        &plugin_config.disabled,
        &plugin_config.enabled,
    )
}

fn config_path() -> PathBuf {
    // Live `$GROK_HOME` first: `grok_home()` is OnceLock and misses EnvGuard/tests.
    xai_dirs::resolve_grok_home()
        .unwrap_or_else(crate::util::grok_home::grok_home)
        .join("config.toml")
}

pub fn user_config_path() -> PathBuf {
    config_path()
}

/// `<dir>/.mlx-agent/config.toml`, or `None` where `dir` has no project agent folder (the home folder).
pub fn project_config_path(dir: &std::path::Path) -> Option<PathBuf> {
    xai_dirs::project_agent_dir(dir).map(|folder| folder.join("config.toml"))
}

/// Checks raw key presence rather than deserializing, so malformed entries (the ones users most need `mcp remove` for) are still reported.
pub fn mcp_server_defined_at(path: &std::path::Path, server_name: &str) -> bool {
    let Ok(root) = crate::config::load_config_file(path) else {
        return false;
    };
    root.get("mcp_servers")
        .and_then(|v| v.as_table())
        .is_some_and(|servers| servers.contains_key(server_name))
}

pub fn load_npm_registry_sync() -> Option<String> {
    let root: TomlValue = crate::config::load_effective_config().ok()?;
    if let TomlValue::Table(table) = root
        && let Some(TomlValue::Table(cli)) = table.get("cli")
    {
        cli.get("npm_registry")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    } else {
        None
    }
}

pub(crate) fn load_gcs_service_account_key_sync() -> Option<String> {
    let root: TomlValue = crate::config::load_effective_config().ok()?;
    if let TomlValue::Table(table) = root
        && let Some(TomlValue::Table(endpoints)) = table.get("endpoints")
    {
        endpoints
            .get("gcs_service_account_key")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    } else {
        None
    }
}
/// `None` lets callers fall through to a remote flag when the user hasn't expressed a local preference.
pub fn use_leader_from_toml_opt(root: &TomlValue) -> Option<bool> {
    if let TomlValue::Table(table) = root
        && let Some(TomlValue::Table(cli)) = table.get("cli")
    {
        cli.get("use_leader").and_then(|v| v.as_bool())
    } else {
        None
    }
}

pub fn use_leader_from_toml(root: &TomlValue) -> bool {
    use_leader_from_toml_opt(root).unwrap_or(false)
}

pub(crate) fn session_registry_from_toml_opt(root: &TomlValue) -> Option<bool> {
    if let TomlValue::Table(table) = root
        && let Some(TomlValue::Table(cli)) = table.get("cli")
    {
        cli.get("session_registry").and_then(|v| v.as_bool())
    } else {
        None
    }
}

/// Overrides `[cli] session_registry`; usable before `~/.grok/config.toml` exists.
pub const SESSION_REGISTRY_ENV_VAR: &str = "GROK_SESSION_REGISTRY";

pub(crate) fn session_registry_from_env_opt() -> Option<bool> {
    xai_grok_config::env_bool(SESSION_REGISTRY_ENV_VAR)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistrySource {
    Env,
    ConfigToml,
}

impl RegistrySource {
    pub const fn label(self) -> &'static str {
        match self {
            RegistrySource::Env => SESSION_REGISTRY_ENV_VAR,
            RegistrySource::ConfigToml => "[cli] session_registry",
        }
    }
}

/// Env var, then `[cli] session_registry`; `None` defers to remote settings.
pub fn session_registry_local_override_sourced(
    root: Option<&TomlValue>,
) -> Option<(bool, RegistrySource)> {
    if let Some(v) = session_registry_from_env_opt() {
        return Some((v, RegistrySource::Env));
    }
    root.and_then(session_registry_from_toml_opt)
        .map(|v| (v, RegistrySource::ConfigToml))
}

/// `config.toml` links to a writable folder and the store's lock files exist, so the config
/// write and both locks succeed in a read-only agent home while the store's atomic write
/// (temp file beside `credentials.json`) fails. Returns the config target and the store path.
#[cfg(all(test, unix))]
pub(crate) fn removed_server_with_an_unwritable_store(
    home: &std::path::Path,
) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let dotfiles = home.join("dotfiles");
    std::fs::create_dir_all(&dotfiles).unwrap();
    let outside = dotfiles.join("config.toml");
    std::fs::write(
        &outside,
        "[mcp_servers.keep]\ncommand = \"true\"\n\
         [mcp_servers.svc]\nurl = \"https://a.example.com/mcp\"\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside, home.join("config.toml")).unwrap();
    let store = home.join("credentials.json");
    std::fs::write(
        &store,
        r#"{"oauth": {"svc:https://a.example.com/mcp": {"client_id": "c"}}}"#,
    )
    .unwrap();
    std::fs::write(home.join(".config-init.lock"), "").unwrap();
    std::fs::write(home.join("credentials.lock"), "").unwrap();
    std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o555)).unwrap();
    (outside, store)
}

/// Makes the agent home writable again, also when the test panics.
#[cfg(all(test, unix))]
pub(crate) fn restore_writable(home: &std::path::Path) -> impl Drop + use<> {
    struct Writable(std::path::PathBuf);
    impl Drop for Writable {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    Writable(home.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use toml::Value as TomlValue;

    #[test]
    #[serial_test::serial]
    fn session_registry_local_override_precedence() {
        let toml_true: TomlValue = toml::from_str("[cli]\nsession_registry = true").unwrap();
        {
            let _g = xai_grok_test_support::EnvGuard::set(SESSION_REGISTRY_ENV_VAR, "false");
            assert_eq!(
                session_registry_local_override_sourced(Some(&toml_true)),
                Some((false, RegistrySource::Env)),
                "env wins and reports itself as the source"
            );
        }
        {
            let _g = xai_grok_test_support::EnvGuard::set(SESSION_REGISTRY_ENV_VAR, "bogus");
            assert_eq!(
                session_registry_local_override_sourced(Some(&toml_true)),
                Some((true, RegistrySource::ConfigToml)),
                "unrecognized env values defer to config.toml"
            );
        }
        {
            let _g = xai_grok_test_support::EnvGuard::unset(SESSION_REGISTRY_ENV_VAR);
            assert_eq!(session_registry_local_override_sourced(None), None);
        }
    }

    #[test]
    #[serial_test::serial]
    fn load_cli_plugin_registry_includes_project_config_path_plugins() {
        let home = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());

        let repo = tempfile::tempdir().unwrap();
        git2::Repository::init(repo.path()).unwrap();

        let plugin_dir = repo.path().join("proj-plugin");
        let agents_dir = plugin_dir.join("agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        std::fs::write(
            plugin_dir.join("plugin.json"),
            r#"{"name": "proj-plugin", "agents": "./agents"}"#,
        )
        .unwrap();
        std::fs::write(
            agents_dir.join("reviewer.md"),
            "---\nname: reviewer\ndescription: Project reviewer\n---\nBody.\n",
        )
        .unwrap();

        let grok = repo.path().join(".mlx-agent");
        std::fs::create_dir_all(&grok).unwrap();
        std::fs::write(
            grok.join("config.toml"),
            format!("[plugins]\npaths = [\"{}\"]\n", plugin_dir.display()),
        )
        .unwrap();

        let registry = load_cli_plugin_registry(repo.path());
        assert!(
            registry.get("proj-plugin").is_some(),
            "project [plugins].paths plugin must be discovered"
        );
        let agents = xai_grok_agent::discovery::plugin_agents(&registry);
        assert!(
            agents
                .iter()
                .any(|a| a.qualified_name == "proj-plugin:reviewer"),
            "project config-path plugin agent must be enumerable, got: {:?}",
            agents.iter().map(|a| &a.qualified_name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn mcp_server_defined_at_checks_raw_key_presence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[mcp_servers.broken]\nurll = \"https://x.example\"\n",
        )
        .unwrap();

        assert!(mcp_server_defined_at(&path, "broken"));
        assert!(!mcp_server_defined_at(&path, "other"));
        assert!(!mcp_server_defined_at(
            &dir.path().join("missing.toml"),
            "broken"
        ));
    }

    #[test]
    fn test_use_leader_parsing_true() {
        let toml_str = r#"
[cli]
use_leader = true
"#;
        let root: TomlValue = toml::from_str(toml_str).unwrap();
        assert!(use_leader_from_toml(&root));
    }

    #[test]
    fn test_use_leader_parsing_false() {
        let toml_str = r#"
[cli]
use_leader = false
"#;
        let root: TomlValue = toml::from_str(toml_str).unwrap();
        assert!(!use_leader_from_toml(&root));
    }

    #[test]
    fn test_use_leader_default_false() {
        let toml_str = r#"
[cli]
auto_update = true
"#;
        let root: TomlValue = toml::from_str(toml_str).unwrap();
        assert!(!use_leader_from_toml(&root));
    }

    #[test]
    fn test_use_leader_no_cli_section() {
        let toml_str = r#"
[models]
default = "grok-code-fast-1"
"#;
        let root: TomlValue = toml::from_str(toml_str).unwrap();
        if let TomlValue::Table(ref table) = root {
            let has_cli = table.get("cli").is_some();
            assert!(!has_cli);
        }
        assert!(!use_leader_from_toml(&root));
    }

    #[test]
    fn test_use_leader_opt_returns_some_true() {
        let toml_str = r#"
[cli]
use_leader = true
"#;
        let root: TomlValue = toml::from_str(toml_str).unwrap();
        assert_eq!(use_leader_from_toml_opt(&root), Some(true));
    }

    #[test]
    fn test_use_leader_opt_returns_some_false() {
        let toml_str = r#"
[cli]
use_leader = false
"#;
        let root: TomlValue = toml::from_str(toml_str).unwrap();
        assert_eq!(use_leader_from_toml_opt(&root), Some(false));
    }

    #[test]
    fn test_use_leader_opt_returns_none_when_absent() {
        let toml_str = r#"
[cli]
auto_update = true
"#;
        let root: TomlValue = toml::from_str(toml_str).unwrap();
        assert_eq!(use_leader_from_toml_opt(&root), None);
    }

    #[test]
    fn test_use_leader_opt_returns_none_when_no_cli_section() {
        let toml_str = r#"
[models]
default = "grok-code-fast-1"
"#;
        let root: TomlValue = toml::from_str(toml_str).unwrap();
        assert_eq!(use_leader_from_toml_opt(&root), None);
    }

    #[test]
    fn skills_config_default_is_empty() {
        let cfg = SkillsConfig::default();
        assert!(cfg.paths.is_empty());
        assert!(cfg.ignore.is_empty());
    }

    #[test]
    fn skills_config_parses_paths_and_ignore() {
        let root = toml::from_str::<TomlValue>(
            r#"
[skills]
paths = ["~/.grok/skills", "~/.grok/skills/special/SKILL.md"]
ignore = ["~/.grok/skills/noisy/SKILL.md"]
"#,
        )
        .unwrap();
        let TomlValue::Table(ref table) = root else {
            panic!()
        };
        let cfg = table
            .get("skills")
            .and_then(|v| v.clone().try_into::<SkillsConfig>().ok())
            .unwrap_or_default();
        assert_eq!(
            cfg.paths,
            vec!["~/.grok/skills", "~/.grok/skills/special/SKILL.md"]
        );
        assert_eq!(cfg.ignore, vec!["~/.grok/skills/noisy/SKILL.md"]);
    }

    #[test]
    fn mcp_json_candidate_paths_include_missing_files() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("a").join("b");
        std::fs::create_dir_all(&nested).unwrap();
        git2::Repository::init(tmp.path()).unwrap();

        let paths = mcp_json_candidate_paths(&nested);
        assert_eq!(
            paths,
            vec![
                tmp.path().join(".mcp.json"),
                tmp.path().join("a").join(".mcp.json"),
                nested.join(".mcp.json"),
            ]
        );
    }

    #[tokio::test]
    async fn mcp_preferences_save_refuses_corrupt_file_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp_preferences.json");
        std::fs::write(&path, "not json").unwrap();
        let prefs = McpPreferencesFile {
            version: 1,
            servers: HashMap::from([(
                "acme".to_string(),
                McpServerPreferences {
                    values: HashMap::from([("site".to_string(), "us5".to_string())]),
                    source: Some(McpPreferenceSource {
                        kind: "plugin".to_string(),
                        plugin: Some("acme".to_string()),
                        scope: None,
                    }),
                    updated_at: Some("2026-06-19T00:00:00Z".to_string()),
                },
            )]),
        };

        assert!(save_mcp_preferences_to(&path, &prefs).await.is_err());

        std::fs::remove_file(&path).unwrap();
        save_mcp_preferences_to(&path, &prefs).await.unwrap();
        let loaded = load_mcp_preferences_from(&path).file();
        let Some(acme) = loaded.servers.get("acme") else {
            panic!("expected acme server: {:?}", loaded.servers);
        };
        assert_eq!(acme.values.get("site").map(String::as_str), Some("us5"));
        assert_eq!(
            acme.source.as_ref().and_then(|s| s.plugin.as_deref()),
            Some("acme")
        );
    }

    #[tokio::test]
    async fn upsert_mcp_server_at_refuses_an_unparseable_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[models\ndefault = \"grok-4.6\"\n").unwrap();
        let config = McpServerConfig {
            transport: McpServerTransportConfig::Stdio {
                command: "/bin/echo".to_string(),
                args: vec![],
                env: None,
                cwd: None,
            },
            enabled: true,
            oauth: None,
            setup: None,
            startup_timeout_sec: None,
            tool_timeout_sec: None,
            tool_timeouts: None,
            expose_image_base64: None,
        };

        let err = upsert_mcp_server_at(&path, "qa-echo", McpServerUpsert::plain(config))
            .await
            .unwrap_err();

        assert!(err.to_string().contains("unparseable"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[models\ndefault = \"grok-4.6\"\n",
            "the file must be untouched"
        );
        let err = delete_mcp_server_config_at(&path, "qa-echo", dir.path(), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unparseable"), "{err}");
    }

    #[test]
    fn apply_mcp_server_enabled_updates_array_and_per_server_field() {
        let mut root: TomlValue = toml::from_str(
            r#"
[mcp_servers.local]
command = "npx"
enabled = true
"#,
        )
        .unwrap();
        let table = root.as_table_mut().unwrap();

        apply_mcp_server_enabled(table, "local", false);
        let disabled = table
            .get("disabled_mcp_servers")
            .and_then(|v| v.as_array())
            .expect("disabled_mcp_servers array");
        assert_eq!(disabled.len(), 1);
        assert_eq!(disabled.first().and_then(|v| v.as_str()), Some("local"));
        assert_eq!(
            table
                .get("mcp_servers")
                .and_then(|v| v.as_table())
                .and_then(|s| s.get("local"))
                .and_then(|v| v.as_table())
                .and_then(|s| s.get("enabled"))
                .and_then(|v| v.as_bool()),
            Some(false)
        );

        apply_mcp_server_enabled(table, "local", true);
        assert!(table.get("disabled_mcp_servers").is_none());
        assert_eq!(
            table
                .get("mcp_servers")
                .and_then(|v| v.as_table())
                .and_then(|s| s.get("local"))
                .and_then(|v| v.as_table())
                .and_then(|s| s.get("enabled"))
                .and_then(|v| v.as_bool()),
            Some(true)
        );
    }

    #[test]
    fn apply_mcp_server_enabled_managed_name_only_updates_array() {
        let mut root: TomlValue = toml::from_str("disabled_mcp_servers = []\n").unwrap();
        let table = root.as_table_mut().unwrap();

        apply_mcp_server_enabled(table, "grok_com_slack", false);
        let disabled = table
            .get("disabled_mcp_servers")
            .and_then(|v| v.as_array())
            .expect("disabled_mcp_servers array");
        assert_eq!(disabled.len(), 1);
        assert_eq!(
            disabled.first().and_then(|v| v.as_str()),
            Some("grok_com_slack")
        );
        assert!(table.get("mcp_servers").is_none());

        apply_mcp_server_enabled(table, "grok_com_slack", true);
        assert!(table.get("disabled_mcp_servers").is_none());
        assert!(table.get("mcp_servers").is_none());
    }

    #[tokio::test]
    async fn clear_sticky_project_disabled_at_only_flips_false() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
[mcp_servers.proj]
command = "npx"
enabled = false
"#,
        )
        .unwrap();
        assert!(
            clear_sticky_project_disabled_at(&path, "proj")
                .await
                .unwrap()
        );
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("enabled = true"), "{body}");
        assert!(
            !clear_sticky_project_disabled_at(&path, "proj")
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn an_unparseable_project_file_is_reported_by_place_only() {
        const SENTINEL: &str = "sk-project-sentinel-2c71";
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(
            &path,
            format!("[mcp_servers.proj]\nenabled = false\napi_key = \"{SENTINEL}\n"),
        )
        .unwrap();
        let message = clear_sticky_project_disabled_at(&path, "proj")
            .await
            .unwrap_err()
            .to_string();
        assert!(message.contains("line 3, column"), "{message}");
        assert!(!message.contains(SENTINEL), "{message}");
    }

    #[tokio::test]
    async fn enable_unstick_only_touches_nearest_project_definition() {
        let tmp = tempfile::tempdir().unwrap();
        git2::Repository::init(tmp.path()).unwrap();
        let nested = tmp.path().join("pkg");
        std::fs::create_dir_all(nested.join(".mlx-agent")).unwrap();
        std::fs::create_dir_all(tmp.path().join(".mlx-agent")).unwrap();

        let sticky = r#"
# keep me
[mcp_servers.svc]
command = "npx"
enabled = false
"#;
        let ancestor = tmp.path().join(".mlx-agent").join("config.toml");
        let nearer = nested.join(".mlx-agent").join("config.toml");
        std::fs::write(&ancestor, sticky).unwrap();
        std::fs::write(&nearer, sticky).unwrap();

        assert_eq!(
            nearest_project_mcp_definition(&nested, "svc").as_ref(),
            Some(&nearer)
        );

        let path = nearest_project_mcp_definition(&nested, "svc").unwrap();
        clear_sticky_project_disabled_at(&path, "svc")
            .await
            .unwrap();

        let nearer_body = std::fs::read_to_string(&nearer).unwrap();
        assert!(
            nearer_body.contains("enabled = true"),
            "nearest should be unstuck: {nearer_body}"
        );
        assert!(
            nearer_body.contains("# keep me"),
            "toml_edit must preserve comments: {nearer_body}"
        );
        let ancestor_body = std::fs::read_to_string(&ancestor).unwrap();
        assert!(
            ancestor_body.contains("enabled = false"),
            "shadowed ancestor must stay sticky: {ancestor_body}"
        );

        set_sticky_project_disabled_at(&nearer, "svc")
            .await
            .unwrap();
        let re_stuck = std::fs::read_to_string(&nearer).unwrap();
        assert!(
            re_stuck.contains("enabled = false"),
            "re-stick must set enabled=false: {re_stuck}"
        );
        assert!(
            re_stuck.contains("# keep me"),
            "re-stick must preserve comments: {re_stuck}"
        );
    }

    #[tokio::test]
    async fn restore_mcp_server_enabled_after_enable_scopes_tiers() {
        let project = tempfile::tempdir().unwrap();
        let project_cfg = project.path().join("config.toml");
        std::fs::write(
            &project_cfg,
            r#"
# keep me
[mcp_servers.svc]
command = "true"
enabled = false
"#,
        )
        .unwrap();

        clear_sticky_project_disabled_at(&project_cfg, "svc")
            .await
            .unwrap();
        let unstuck = std::fs::read_to_string(&project_cfg).unwrap();
        assert!(unstuck.contains("enabled = true"), "{unstuck}");
        assert!(unstuck.contains("# keep me"), "{unstuck}");

        restore_mcp_server_enabled_after_enable("svc", std::slice::from_ref(&project_cfg))
            .await
            .unwrap();

        let project_body = std::fs::read_to_string(&project_cfg).unwrap();
        assert!(project_body.contains("enabled = false"), "{project_body}");
        assert!(project_body.contains("# keep me"), "{project_body}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn project_enable_replaces_config_symlink_not_referent() {
        let tmp = tempfile::tempdir().unwrap();
        git2::Repository::init(tmp.path()).unwrap();
        let grok = tmp.path().join(".mlx-agent");
        std::fs::create_dir_all(&grok).unwrap();
        let outside = tmp.path().join("outside.toml");
        std::fs::write(
            &outside,
            r#"
[mcp_servers.svc]
command = "true"
enabled = false
"#,
        )
        .unwrap();
        let project_cfg = grok.join("config.toml");
        std::os::unix::fs::symlink(&outside, &project_cfg).unwrap();

        assert!(
            clear_sticky_project_disabled_at(&project_cfg, "svc")
                .await
                .unwrap()
        );
        assert!(
            !std::fs::symlink_metadata(&project_cfg)
                .unwrap()
                .file_type()
                .is_symlink(),
            "project slot must become a regular file"
        );
        let body = std::fs::read_to_string(&project_cfg).unwrap();
        assert!(body.contains("enabled = true"), "{body}");
        assert!(
            std::fs::read_to_string(&outside)
                .unwrap()
                .contains("enabled = false"),
            "external referent must stay sticky-disabled"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn persist_mcp_toml_follows_user_config_symlink() {
        let home = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        let outside = home.path().join("dotfiles").join("config.toml");
        std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
        std::fs::write(&outside, "[mcp_servers.keep]\ncommand = \"true\"\n").unwrap();
        let slot = home.path().join("config.toml");
        std::os::unix::fs::symlink(&outside, &slot).unwrap();

        persist_mcp_toml(
            &config_path(),
            "[mcp_servers.keep]\ncommand = \"true\"\nenabled = false\n",
        )
        .await
        .unwrap();
        assert!(
            std::fs::symlink_metadata(&slot)
                .unwrap()
                .file_type()
                .is_symlink(),
            "user slot must stay a symlink"
        );
        assert_eq!(outside, std::fs::read_link(&slot).unwrap());
        assert!(
            std::fs::read_to_string(&outside)
                .unwrap()
                .contains("enabled = false")
        );
    }

    fn test_stdio_server() -> McpServerConfig {
        toml::from_str("command = \"true\"\n").expect("stdio fixture")
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn upsert_mcp_server_at_refuses_unparseable() {
        let home = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        let slot = home.path().join("config.toml");
        std::fs::write(&slot, "not = [valid\n").unwrap();
        let err = upsert_mcp_server_at(
            &config_path(),
            "svc",
            McpServerUpsert::plain(test_stdio_server()),
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("unparseable"),
            "expected refuse, got {err}"
        );
        assert_eq!(
            std::fs::read_to_string(&slot).unwrap(),
            "not = [valid\n",
            "file must be left intact"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn upsert_mcp_server_at_follows_user_symlink() {
        let home = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        let outside = home.path().join("dotfiles").join("config.toml");
        std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
        std::fs::write(&outside, "[mcp_servers.keep]\ncommand = \"true\"\n").unwrap();
        let slot = home.path().join("config.toml");
        std::os::unix::fs::symlink(&outside, &slot).unwrap();

        upsert_mcp_server_at(
            &config_path(),
            "svc",
            McpServerUpsert::plain(test_stdio_server()),
        )
        .await
        .unwrap();
        assert!(
            std::fs::symlink_metadata(&slot)
                .unwrap()
                .file_type()
                .is_symlink(),
            "user slot must stay a symlink"
        );
        let body = std::fs::read_to_string(&outside).unwrap();
        assert!(body.contains("[mcp_servers.svc]"), "{body}");
        assert!(body.contains("[mcp_servers.keep]"), "{body}");
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn save_mcp_disabled_tools_follows_user_symlink() {
        let home = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        let outside = home.path().join("dotfiles").join("config.toml");
        std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
        std::fs::write(&outside, "[mcp_servers.keep]\ncommand = \"true\"\n").unwrap();
        let slot = home.path().join("config.toml");
        std::os::unix::fs::symlink(&outside, &slot).unwrap();

        save_mcp_disabled_tools("keep", &["tool_a".to_string()])
            .await
            .unwrap();
        assert!(
            std::fs::symlink_metadata(&slot)
                .unwrap()
                .file_type()
                .is_symlink(),
            "user slot must stay a symlink"
        );
        let body = std::fs::read_to_string(&outside).unwrap();
        assert!(body.contains("[mcp_servers.keep]"), "{body}");
        assert!(body.contains("disabled_mcp_tools"), "{body}");
        assert!(body.contains("tool_a"), "{body}");
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn save_mcp_disabled_tools_refuses_unparseable() {
        let home = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        let slot = home.path().join("config.toml");
        std::fs::write(&slot, "not = [valid\n").unwrap();
        let err = save_mcp_disabled_tools("svc", &["tool_a".to_string()])
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("unparseable"),
            "expected refuse, got {err}"
        );
        assert_eq!(std::fs::read_to_string(&slot).unwrap(), "not = [valid\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn delete_mcp_server_config_at_follows_user_symlink() {
        let home = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        let outside = home.path().join("dotfiles").join("config.toml");
        std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
        std::fs::write(
            &outside,
            "[mcp_servers.keep]\ncommand = \"true\"\n[mcp_servers.svc]\ncommand = \"true\"\n",
        )
        .unwrap();
        let slot = home.path().join("config.toml");
        std::os::unix::fs::symlink(&outside, &slot).unwrap();

        assert!(matches!(
            delete_mcp_server_config_at(&config_path(), "svc", home.path(), None)
                .await
                .unwrap(),
            McpServerDeletion::Removed
        ));
        assert!(
            std::fs::symlink_metadata(&slot)
                .unwrap()
                .file_type()
                .is_symlink(),
            "user slot must stay a symlink"
        );
        let body = std::fs::read_to_string(&outside).unwrap();
        assert!(!body.contains("[mcp_servers.svc]"), "{body}");
        assert!(body.contains("[mcp_servers.keep]"), "{body}");
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn delete_mcp_server_config_at_refuses_unparseable() {
        let home = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        let slot = home.path().join("config.toml");
        std::fs::write(&slot, "not = [valid\n").unwrap();
        let err = delete_mcp_server_config_at(&config_path(), "svc", home.path(), None)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("unparseable"),
            "expected refuse, got {err}"
        );
        assert_eq!(std::fs::read_to_string(&slot).unwrap(), "not = [valid\n");
    }

    /// A store at `home` holding a sign-in under each key.
    fn store_with_sign_ins(home: &std::path::Path, keys: &[&str]) -> std::path::PathBuf {
        let oauth: serde_json::Map<String, serde_json::Value> = keys
            .iter()
            .map(|key| (key.to_string(), serde_json::json!({"client_id": "c"})))
            .collect();
        let store = home.join("credentials.json");
        std::fs::write(&store, serde_json::json!({ "oauth": oauth }).to_string()).unwrap();
        store
    }

    fn stored_sign_ins(store: &std::path::Path) -> Vec<String> {
        let document: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(store).unwrap()).unwrap();
        let mut keys: Vec<String> = document["oauth"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        keys.sort();
        keys
    }

    /// `project/.mlx-agent/config.toml` with `body`.
    fn project_config(project: &std::path::Path, body: &str) -> std::path::PathBuf {
        let folder = project.join(".mlx-agent");
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("config.toml");
        std::fs::write(&path, body).unwrap();
        path
    }

    const SVC_AT_A: &str = "[mcp_servers.svc]\nurl = \"https://a.example.com/mcp\"\n";
    const SVC_AT_B: &str = "[mcp_servers.svc]\nurl = \"https://b.example.com/mcp\"\n";
    const SIGN_IN_A: &str = "svc:https://a.example.com/mcp";
    const SIGN_IN_B: &str = "svc:https://b.example.com/mcp";
    const SIGN_IN_OLD: &str = "svc:https://old.example.com/mcp";

    async fn delete_in(
        path: &std::path::Path,
        name: &str,
        cwd: &std::path::Path,
    ) -> McpServerDeletion {
        delete_mcp_server_config_at(path, name, cwd, None)
            .await
            .unwrap()
    }

    /// Each scope's definition owns the sign-in of its own URL: removing one leaves the other's,
    /// and a sign-in of a URL no removed definition had stays too.
    #[tokio::test]
    #[serial_test::serial]
    async fn deleting_a_server_removes_only_the_sign_in_of_its_own_url() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        std::fs::write(home.path().join("config.toml"), SVC_AT_A).unwrap();
        let project_path = project_config(project.path(), SVC_AT_B);
        let store = store_with_sign_ins(home.path(), &[SIGN_IN_A, SIGN_IN_B, SIGN_IN_OLD]);

        assert!(matches!(
            delete_in(&config_path(), "svc", project.path()).await,
            McpServerDeletion::Removed
        ));
        assert_eq!(stored_sign_ins(&store), vec![SIGN_IN_B, SIGN_IN_OLD]);

        assert!(matches!(
            delete_in(&project_path, "svc", project.path()).await,
            McpServerDeletion::Removed
        ));
        assert_eq!(stored_sign_ins(&store), vec![SIGN_IN_OLD]);
    }

    /// Another scope still defines the server at the same URL and signs in with the same entry.
    #[tokio::test]
    #[serial_test::serial]
    async fn deleting_a_server_keeps_a_sign_in_another_scope_still_uses() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        std::fs::write(home.path().join("config.toml"), SVC_AT_A).unwrap();
        let project_path = project_config(project.path(), SVC_AT_A);
        let store = store_with_sign_ins(home.path(), &[SIGN_IN_A]);

        delete_in(&project_path, "svc", project.path()).await;
        assert_eq!(stored_sign_ins(&store), vec![SIGN_IN_A]);

        delete_in(&config_path(), "svc", project.path()).await;
        assert!(stored_sign_ins(&store).is_empty());
    }

    /// Removing the user definition while the folder's project config still defines the server at
    /// the same URL: the project definition signs in with the entry, which stays.
    #[tokio::test]
    #[serial_test::serial]
    async fn deleting_a_server_keeps_a_sign_in_a_project_config_still_uses() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        std::fs::write(home.path().join("config.toml"), SVC_AT_A).unwrap();
        project_config(project.path(), SVC_AT_A);
        let store = store_with_sign_ins(home.path(), &[SIGN_IN_A]);

        assert!(matches!(
            delete_in(&config_path(), "svc", project.path()).await,
            McpServerDeletion::Removed
        ));
        assert_eq!(stored_sign_ins(&store), vec![SIGN_IN_A]);
    }

    /// A disabled definition is still a definition: turned back on, it signs in with the entry. So
    /// it keeps the sign-in of another definition's removal, and its own removal takes it.
    #[tokio::test]
    #[serial_test::serial]
    async fn a_disabled_definition_counts_for_the_sign_in_of_its_url() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        std::fs::write(home.path().join("config.toml"), SVC_AT_A).unwrap();
        let disabled = format!("{SVC_AT_A}enabled = false\n");
        let project_path = project_config(project.path(), &disabled);
        let store = store_with_sign_ins(home.path(), &[SIGN_IN_A]);

        delete_in(&config_path(), "svc", project.path()).await;
        assert_eq!(stored_sign_ins(&store), vec![SIGN_IN_A]);

        assert!(matches!(
            delete_in(&project_path, "svc", project.path()).await,
            McpServerDeletion::Removed
        ));
        assert!(stored_sign_ins(&store).is_empty());
    }

    /// A project `.mcp.json` (read as it is, never written) still defines the server at that URL.
    #[tokio::test]
    #[serial_test::serial]
    async fn deleting_a_server_keeps_a_sign_in_an_mcp_json_server_still_uses() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        std::fs::write(home.path().join("config.toml"), SVC_AT_A).unwrap();
        std::fs::write(
            project.path().join(".mcp.json"),
            r#"{"mcpServers": {"svc": {"type": "http", "url": "https://a.example.com/mcp"}}}"#,
        )
        .unwrap();
        let store = store_with_sign_ins(home.path(), &[SIGN_IN_A]);

        assert!(matches!(
            delete_in(&config_path(), "svc", project.path()).await,
            McpServerDeletion::Removed
        ));
        assert_eq!(stored_sign_ins(&store), vec![SIGN_IN_A]);
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn delete_mcp_server_config_at_removes_only_that_servers_sign_ins() {
        let home = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        std::fs::write(
            home.path().join("config.toml"),
            "[mcp_servers.keep]\nurl = \"https://k.example.com/mcp\"\n\
             [mcp_servers.svc]\nurl = \"https://a.example.com/mcp\"\n",
        )
        .unwrap();
        let store = home.path().join("credentials.json");
        std::fs::write(
            &store,
            r#"{"oauth": {
                "svc:https://a.example.com/mcp": {"client_id": "c"},
                "svc:https://b.example.com/mcp": {"client_id": "c"},
                "svcx:https://a.example.com/mcp": {"client_id": "c"},
                "keep:https://k.example.com/mcp": {"client_id": "c"}
            }}"#,
        )
        .unwrap();

        assert!(matches!(
            delete_mcp_server_config_at(&config_path(), "svc", home.path(), None)
                .await
                .unwrap(),
            McpServerDeletion::Removed
        ));
        let document: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        let mut keys: Vec<&str> = document["oauth"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "keep:https://k.example.com/mcp",
                "svc:https://b.example.com/mcp",
                "svcx:https://a.example.com/mcp"
            ]
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn delete_mcp_server_config_at_keeps_the_config_when_sign_ins_cannot_be_removed() {
        let home = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        let config = "[mcp_servers.svc]\nurl = \"https://a.example.com/mcp\"\n";
        std::fs::write(home.path().join("config.toml"), config).unwrap();
        let store = home.path().join("credentials.json");
        std::fs::write(&store, br#"{"oauth": {"svc:https://a.example.com/mcp": {"#).unwrap();

        let err = delete_mcp_server_config_at(&config_path(), "svc", home.path(), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("was not removed"), "{err}");
        assert_eq!(
            std::fs::read_to_string(home.path().join("config.toml")).unwrap(),
            config
        );
        assert_eq!(
            std::fs::read(&store).unwrap(),
            br#"{"oauth": {"svc:https://a.example.com/mcp": {"#
        );
    }

    /// The config write fails after the server was taken out of the table: its sign-ins must
    /// still be in the store, since the server is still configured.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn delete_mcp_server_config_at_keeps_the_sign_ins_when_the_config_cannot_be_written() {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        let dotfiles = home.path().join("dotfiles");
        std::fs::create_dir_all(&dotfiles).unwrap();
        let outside = dotfiles.join("config.toml");
        let config = "[mcp_servers.svc]\nurl = \"https://a.example.com/mcp\"\n";
        std::fs::write(&outside, config).unwrap();
        std::os::unix::fs::symlink(&outside, home.path().join("config.toml")).unwrap();
        let store = home.path().join("credentials.json");
        let signed_in = r#"{"oauth": {"svc:https://a.example.com/mcp": {"client_id": "c"}}}"#;
        std::fs::write(&store, signed_in).unwrap();
        // The atomic write puts its temp file beside the target, so a read-only target directory
        // fails the publish while the agent home (lock, store) stays writable.
        std::fs::set_permissions(&dotfiles, std::fs::Permissions::from_mode(0o555)).unwrap();

        let result = delete_mcp_server_config_at(&config_path(), "svc", home.path(), None).await;
        std::fs::set_permissions(&dotfiles, std::fs::Permissions::from_mode(0o755)).unwrap();

        let err = result.unwrap_err();
        assert!(err.to_string().contains("failed to write"), "{err}");
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), config);
        let document: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        assert!(
            document["oauth"]
                .get("svc:https://a.example.com/mcp")
                .is_some(),
            "the sign-in of a server that is still configured was removed: {document}"
        );
    }

    /// The config is written, then the store write fails: the server is gone from the config, so
    /// the delete reports it removed and carries the sign-in failure beside it.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn delete_mcp_server_config_at_reports_kept_sign_ins_of_a_removed_server() {
        let home = tempfile::tempdir().unwrap();
        let _env = xai_grok_test_support::EnvGuard::set("GROK_HOME", home.path());
        let (outside, store) = removed_server_with_an_unwritable_store(home.path());
        let _writable = restore_writable(home.path());

        let result = delete_mcp_server_config_at(&config_path(), "svc", home.path(), None).await;

        let McpServerDeletion::SignInsKept(err) = result.unwrap() else {
            panic!("expected SignInsKept");
        };
        assert!(
            err.to_string().starts_with(
                "MCP server 'svc' was removed, but its sign-in could not be removed: "
            ),
            "{err}"
        );
        assert!(
            err.to_string()
                .ends_with("`mlx agent mcp remove svc --leftover-sign-ins`"),
            "{err}"
        );
        let body = std::fs::read_to_string(&outside).unwrap();
        assert!(!body.contains("[mcp_servers.svc]"), "{body}");
        assert!(body.contains("[mcp_servers.keep]"), "{body}");
        assert!(
            std::fs::read_to_string(store)
                .unwrap()
                .contains("svc:https://a.example.com/mcp"),
            "the failed store write must leave the sign-in in place"
        );
    }

    #[tokio::test]
    async fn write_toml_table_if_changed_refuses_unparseable() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("broken.toml");
        std::fs::write(&path, "not = [valid\n").unwrap();
        let err = write_toml_table_if_changed(&path, |_t| {})
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("unparseable"),
            "expected refuse, got {err}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "not = [valid\n",
            "file must be left intact"
        );
    }
}
