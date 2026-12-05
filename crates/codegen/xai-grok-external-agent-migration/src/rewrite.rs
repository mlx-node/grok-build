use std::collections::HashSet;
use std::path::{Path, PathBuf};

use toml::Value as TomlValue;
use toml::map::Map as TomlMap;
use tracing::{info, warn};

use super::config_values::{
    ImportPermission, ImportPlan, ImportResult, ImportRuleAction, ImportScope, ImportableItem,
    PathKind, format_rule_string,
};
use super::error::MigrationError;
use super::hooks_cla::apply_hooks_to_dir;
use super::mcp::StagedValue;
use super::mcp::merge_mcp_servers;
use super::scope::find_project_root;
use xai_grok_config::config_write::{CONFIG_LOCK_FILE, ConfigLeaf, ConfigWriteLock, read_config};
use xai_grok_config::mcp_servers::{McpServerSource, SecretOrigin};
use xai_grok_config::{USER_CONFIG_FILENAME, grok_home, user_config_file};
use xai_grok_secrets::{CredentialStore, SecretsError, ValueBinding};

/// Opens the credential store that imported MCP values go to; called only when there is one.
pub(crate) type OpenStore<'a> = &'a dyn Fn() -> Result<CredentialStore, SecretsError>;

pub fn write_import_marker(grok_home: &Path) -> Result<(), MigrationError> {
    let config_path = user_config_file(grok_home);
    edit_config_root(
        grok_home,
        &config_path,
        ImportScope::Global,
        "refusing to write import marker",
        |table| {
            let compat = table
                .entry("claude_compat")
                .or_insert_with(|| TomlValue::Table(TomlMap::new()));
            let compat_table = compat.as_table_mut().ok_or(MigrationError::NotATable {
                section: "[claude_compat]",
            })?;
            compat_table.insert("imported".to_string(), TomlValue::Boolean(true));
            Ok((1, ()))
        },
        |(), publish| publish(),
    )?;
    Ok(())
}

/// The project agent folder an import from `cwd` writes: the one at the project root, `None` in the home folder.
#[must_use]
pub fn project_import_dir(cwd: &Path) -> Option<PathBuf> {
    xai_dirs::project_agent_dir(&find_project_root(cwd))
}

pub fn apply_import(plan: &ImportPlan, cwd: &Path) -> Result<ImportResult, MigrationError> {
    apply_import_in(
        plan,
        &find_project_root(cwd),
        xai_dirs::home_dir().as_deref(),
        xai_dirs::resolve_grok_home().as_deref(),
        &xai_grok_secrets::open_default,
    )
}

/// # Errors
/// A project item with no project folder fails the import before anything is written.
fn apply_import_in(
    plan: &ImportPlan,
    project_root: &Path,
    home: Option<&Path>,
    agent_home: Option<&Path>,
    open_store: OpenStore<'_>,
) -> Result<ImportResult, MigrationError> {
    let mut result = ImportResult::default();
    let project_dir = if plan.project_items.is_empty() {
        None
    } else {
        Some(
            xai_dirs::project_agent_dir_in(project_root, home, agent_home).ok_or_else(|| {
                MigrationError::NoProjectFolder {
                    path: project_root.to_path_buf(),
                }
            })?,
        )
    };

    let lock_home = grok_home();
    if !plan.global_items.is_empty() {
        result.global_count = apply_items_to_grok_dir(
            &lock_home,
            &lock_home,
            &plan.global_items,
            ImportScope::Global,
            &mut result.modified_files,
            open_store,
        )?;
    }

    if let Some(project_dir) = project_dir {
        xai_dirs::ensure_project_agent_dir_in(project_root, home, agent_home)
            .map_err(|source| MigrationError::io("create directory", &project_dir, source))?;
        result.project_count = apply_items_to_grok_dir(
            &lock_home,
            &project_dir,
            &plan.project_items,
            ImportScope::Project,
            &mut result.modified_files,
            open_store,
        )?;
    }

    Ok(result)
}

fn apply_items_to_grok_dir(
    agent_home: &Path,
    grok_dir: &Path,
    items: &[ImportableItem],
    scope: ImportScope,
    modified_files: &mut Vec<String>,
    open_store: OpenStore<'_>,
) -> Result<usize, MigrationError> {
    let config_path = grok_dir.join(USER_CONFIG_FILENAME);
    let mut count = apply_items_to_config(agent_home, &config_path, items, scope, open_store)?;
    if count > 0 {
        modified_files.push(config_path.to_string_lossy().to_string());
    }

    let hooks_dir = grok_dir.join("hooks");
    let hook_count = apply_hooks_to_dir(&hooks_dir, items)?;
    count += hook_count;
    if hook_count > 0 {
        modified_files.push(
            hooks_dir
                .join("imported-from-claude.json")
                .to_string_lossy()
                .to_string(),
        );
    }

    Ok(count)
}

/// Lock the config of `agent_home`, read `config_path`, and, when `edit` changed something (a
/// non-zero count), hand `commit` what the edit staged and the publish of the new text. A global
/// write follows a symlink at `config_path`; a project write replaces it. A config.toml that does
/// not parse stays unchanged: rewriting it would drop the sections this import does not write.
fn edit_config_root<T>(
    agent_home: &Path,
    config_path: &Path,
    scope: ImportScope,
    action: &'static str,
    edit: impl FnOnce(&mut TomlMap<String, TomlValue>) -> Result<(usize, T), MigrationError>,
    commit: impl FnOnce(T, &dyn Fn() -> Result<(), MigrationError>) -> Result<(), MigrationError>,
) -> Result<usize, MigrationError> {
    let lock = ConfigWriteLock::acquire(agent_home)
        .map_err(|source| MigrationError::io("lock", &agent_home.join(CONFIG_LOCK_FILE), source))?;
    let leaf = match scope {
        ImportScope::Global => ConfigLeaf::Follow,
        ImportScope::Project => ConfigLeaf::Replace,
    };
    let (dest, contents) = read_config(config_path, leaf)
        .map_err(|source| MigrationError::io("read", config_path, source))?;
    let mut root = xai_grok_config::toml_de::parse_value(&contents).map_err(|source| {
        MigrationError::InvalidToml {
            action,
            path: config_path.to_path_buf(),
            source,
        }
    })?;
    let table = root.as_table_mut().ok_or(MigrationError::NotATable {
        section: "config root",
    })?;
    let (count, staged) = edit(table)?;
    if count > 0 {
        let toml_str =
            toml::to_string_pretty(&root).map_err(|source| MigrationError::TomlSerialize {
                path: config_path.to_path_buf(),
                source,
            })?;
        commit(staged, &|| {
            lock.publish_to(config_path, &dest, &toml_str)
                .map_err(|source| MigrationError::io("write", config_path, source))
        })?;
    }
    Ok(count)
}

/// The store key of the config at `config_path`, as the agent computes it when it loads it.
fn config_origin(config_path: &Path, scope: ImportScope) -> Option<String> {
    match scope {
        ImportScope::Global => SecretOrigin::UserToml,
        ImportScope::Project => SecretOrigin::from_source(&McpServerSource::ProjectConfig {
            path: config_path.to_path_buf(),
        }),
    }
    .store_key()
}

/// Store `staged` (opening the store only when there is a value), then publish; a failed publish
/// takes the values out again.
fn store_then_publish(
    open_store: OpenStore<'_>,
    origin: Option<&str>,
    staged: Vec<StagedValue>,
    publish: &dyn Fn() -> Result<(), MigrationError>,
) -> Result<(), MigrationError> {
    let Some(origin) = origin.filter(|_| !staged.is_empty()) else {
        return publish();
    };
    let store = open_store()?;
    let ids: Vec<String> = staged.iter().map(|value| value.secret_ref.id()).collect();
    store.update(|credentials| {
        for staged in staged {
            let binding = ValueBinding {
                origin,
                server: &staged.server,
                dest: &staged.dest,
            };
            if !credentials.insert_value(&staged.secret_ref, staged.value, binding) {
                return Err(MigrationError::SecretIdTaken);
            }
        }
        Ok(())
    })?;
    if let Err(e) = publish() {
        if let Err(cleanup) = store.update(|credentials| {
            credentials.remove_values(ids.iter().map(String::as_str));
            Ok::<_, SecretsError>(())
        }) {
            warn!(error = %cleanup, "imported MCP values stay stored after the failed config write");
        }
        return Err(e);
    }
    Ok(())
}

fn apply_items_to_config(
    agent_home: &Path,
    config_path: &Path,
    items: &[ImportableItem],
    scope: ImportScope,
    open_store: OpenStore<'_>,
) -> Result<usize, MigrationError> {
    let mut permissions = Vec::new();
    let mut env_vars = Vec::new();
    let mut mcp_servers = Vec::new();
    let mut skill_dirs = Vec::new();
    let mut rule_dirs = Vec::new();
    for item in items {
        match item {
            ImportableItem::Permission(rule) => permissions.push(rule),
            ImportableItem::EnvVar { key, value } => env_vars.push((key.as_str(), value.as_str())),
            ImportableItem::McpServer { name, config } => {
                mcp_servers.push((name.as_str(), config.as_ref()))
            }
            ImportableItem::Hook { .. } => {}
            ImportableItem::PathEntry { kind, path } => match kind {
                PathKind::Skill => skill_dirs.push(path.as_str()),
                PathKind::Rule => rule_dirs.push(path.as_str()),
            },
        }
    }

    let origin = config_origin(config_path, scope);
    let count = edit_config_root(
        agent_home,
        config_path,
        scope,
        "refusing to import",
        |table| {
            let mut count = 0usize;
            let mut staged = Vec::new();
            if !permissions.is_empty() {
                count += merge_permissions(table, &permissions)?;
            }
            if !skill_dirs.is_empty() {
                count += merge_paths(table, "extra_skill_dirs", &skill_dirs)?;
            }
            if !rule_dirs.is_empty() {
                count += merge_paths(table, "extra_rule_dirs", &rule_dirs)?;
            }
            if !env_vars.is_empty() {
                count += merge_env_vars(table, &env_vars);
            }
            if !mcp_servers.is_empty() {
                let (added, values) = merge_mcp_servers(table, &mcp_servers, origin.as_deref())?;
                count += added;
                staged = values;
            }
            Ok((count, staged))
        },
        |staged, publish| store_then_publish(open_store, origin.as_deref(), staged, publish),
    )?;
    if count > 0 {
        info!(
            path = %config_path.display(),
            count,
            "Wrote imported settings to config.toml"
        );
    }
    Ok(count)
}

fn merge_permissions(
    table: &mut TomlMap<String, TomlValue>,
    rules: &[&ImportPermission],
) -> Result<usize, MigrationError> {
    let permission = table
        .entry("permission")
        .or_insert_with(|| TomlValue::Table(TomlMap::new()));
    let perm_table = permission.as_table_mut().ok_or(MigrationError::NotATable {
        section: "[permission]",
    })?;

    let mut allow_rules = Vec::new();
    let mut deny_rules = Vec::new();
    let mut ask_rules = Vec::new();
    for rule in rules {
        let formatted = format_rule_string(rule);
        match rule.action {
            ImportRuleAction::Allow => allow_rules.push(formatted),
            ImportRuleAction::Deny => deny_rules.push(formatted),
            ImportRuleAction::Ask => ask_rules.push(formatted),
        }
    }

    let mut count = 0;
    for (key, new_rules) in [
        ("allow", allow_rules),
        ("deny", deny_rules),
        ("ask", ask_rules),
    ] {
        if new_rules.is_empty() {
            continue;
        }
        let arr = perm_table
            .entry(key)
            .or_insert_with(|| TomlValue::Array(Vec::new()));
        let existing = arr
            .as_array_mut()
            .ok_or_else(|| MigrationError::NotAnArray {
                section: format!("permission.{key}"),
            })?;
        count += append_missing_strings(existing, new_rules);
    }
    Ok(count)
}

fn merge_env_vars(table: &mut TomlMap<String, TomlValue>, vars: &[(&str, &str)]) -> usize {
    let env = table
        .entry("env")
        .or_insert_with(|| TomlValue::Table(TomlMap::new()));
    let Some(env_table) = env.as_table_mut() else {
        warn!("[env] in config.toml is not a table, skipping env import");
        return 0;
    };

    let mut count = 0;
    for (key, value) in vars {
        if !env_table.contains_key(*key) {
            env_table.insert((*key).to_string(), TomlValue::String((*value).to_string()));
            count += 1;
        }
    }
    count
}

fn merge_paths(
    table: &mut TomlMap<String, TomlValue>,
    key: &str,
    new_paths: &[&str],
) -> Result<usize, MigrationError> {
    let paths = table
        .entry("paths")
        .or_insert_with(|| TomlValue::Table(TomlMap::new()));
    let paths_table = paths
        .as_table_mut()
        .ok_or(MigrationError::NotATable { section: "[paths]" })?;

    let arr = paths_table
        .entry(key)
        .or_insert_with(|| TomlValue::Array(Vec::new()));
    let existing = arr
        .as_array_mut()
        .ok_or_else(|| MigrationError::NotAnArray {
            section: format!("paths.{key}"),
        })?;
    Ok(append_missing_strings(existing, new_paths.iter().copied()))
}

fn append_missing_strings<S: AsRef<str> + Into<String>>(
    existing: &mut Vec<TomlValue>,
    new_values: impl IntoIterator<Item = S>,
) -> usize {
    let existing_set: HashSet<String> = existing
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();

    let mut count = 0usize;
    for value in new_values {
        if !existing_set.contains(value.as_ref()) {
            existing.push(TomlValue::String(value.into()));
            count += 1;
        }
    }
    count
}

#[cfg(test)]
#[path = "rewrite_tests.rs"]
mod tests;
