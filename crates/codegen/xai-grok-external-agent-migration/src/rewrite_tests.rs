use super::{
    apply_import, apply_import_in, apply_items_to_config, merge_env_vars, merge_paths,
    merge_permissions, store_then_publish, write_import_marker,
};
use crate::{
    ImportPatternMode, ImportPermission, ImportPlan, ImportRuleAction, ImportScope, ImportTool,
    ImportableItem, PathKind,
};
use toml::Value as TomlValue;
use toml::map::Map as TomlMap;
use xai_grok_config::{is_claude_import_marked, user_config_file};

#[test]
fn merge_permissions_dedup() {
    let mut table = TomlMap::new();
    let mut perm = TomlMap::new();
    perm.insert(
        "allow".to_string(),
        TomlValue::Array(vec![TomlValue::String("Bash(npm test)".to_string())]),
    );
    table.insert("permission".to_string(), TomlValue::Table(perm));

    let rule_existing = ImportPermission {
        action: ImportRuleAction::Allow,
        tool: ImportTool::Bash,
        pattern: Some("npm test".to_string()),
        pattern_mode: ImportPatternMode::Glob,
    };
    let rule_new = ImportPermission {
        action: ImportRuleAction::Allow,
        tool: ImportTool::Bash,
        pattern: Some("npm run build".to_string()),
        pattern_mode: ImportPatternMode::Glob,
    };

    let count = merge_permissions(&mut table, &[&rule_existing, &rule_new]).unwrap();
    assert_eq!(count, 1);

    let Some(arr) = table
        .get("permission")
        .and_then(|p| p.get("allow"))
        .and_then(|a| a.as_array())
    else {
        panic!("expected permission.allow: {table:?}");
    };
    let [a0, a1] = arr.as_slice() else {
        panic!("expected two allow rules: {arr:?}");
    };
    assert_eq!(a0.as_str(), Some("Bash(npm test)"));
    assert_eq!(a1.as_str(), Some("Bash(npm run build)"));
}

#[test]
fn merge_env_vars_no_overwrite() {
    let mut table = TomlMap::new();
    let mut env = TomlMap::new();
    env.insert(
        "EXISTING".to_string(),
        TomlValue::String("old_value".to_string()),
    );
    table.insert("env".to_string(), TomlValue::Table(env));

    let count = merge_env_vars(
        &mut table,
        &[("EXISTING", "new_value"), ("NEW_VAR", "value")],
    );
    assert_eq!(count, 1);

    let Some(env_table) = table.get("env").and_then(|v| v.as_table()) else {
        panic!("expected env table: {table:?}");
    };
    assert_eq!(
        env_table.get("EXISTING").and_then(|v| v.as_str()),
        Some("old_value"),
        "existing key should NOT be overwritten"
    );
    assert_eq!(
        env_table.get("NEW_VAR").and_then(|v| v.as_str()),
        Some("value")
    );
}

#[test]
fn merge_env_vars_creates_section() {
    let mut table = TomlMap::new();
    let count = merge_env_vars(&mut table, &[("FOO", "bar")]);
    assert_eq!(count, 1);
    assert_eq!(
        table
            .get("env")
            .and_then(|e| e.get("FOO"))
            .and_then(|v| v.as_str()),
        Some("bar")
    );
}

#[test]
fn write_import_marker_creates_new_file() {
    let dir = tempfile::tempdir().unwrap();
    let grok_home = dir.path().join("sub");
    write_import_marker(&grok_home).unwrap();
    assert!(is_claude_import_marked(&grok_home));
}

#[test]
fn write_import_marker_preserves_existing_content() {
    let dir = tempfile::tempdir().unwrap();
    let path = user_config_file(dir.path());
    std::fs::write(
        &path,
        "[other]\nkey = \"value\"\n\n[mcp_servers.foo]\ncommand = \"x\"\n",
    )
    .unwrap();

    write_import_marker(dir.path()).unwrap();

    let content = std::fs::read_to_string(&path).unwrap();
    let parsed: TomlValue = toml::from_str(&content).unwrap();
    assert_eq!(
        parsed
            .get("other")
            .and_then(|o| o.get("key"))
            .and_then(|v| v.as_str()),
        Some("value")
    );
    assert_eq!(
        parsed
            .get("mcp_servers")
            .and_then(|m| m.get("foo"))
            .and_then(|f| f.get("command"))
            .and_then(|v| v.as_str()),
        Some("x")
    );
    assert_eq!(
        parsed
            .get("claude_compat")
            .and_then(|c| c.get("imported"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );
}

/// toml's own message prints the line the error is on, which may hold a secret.
#[test]
fn an_unparseable_config_is_refused_by_line_and_column_only() {
    const SENTINEL: &str = "sk-import-sentinel-7a3c";
    let dir = tempfile::tempdir().unwrap();
    let path = user_config_file(dir.path());
    let broken = format!("[other]\napi_key = \"{SENTINEL}\n");
    std::fs::write(&path, &broken).unwrap();

    let message = write_import_marker(dir.path()).unwrap_err().to_string();

    assert!(message.contains("line 2, column"), "{message}");
    assert!(!message.contains(SENTINEL), "{message}");
    assert_eq!(broken, std::fs::read_to_string(&path).unwrap());
}

#[test]
fn write_import_marker_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    write_import_marker(dir.path()).unwrap();
    write_import_marker(dir.path()).unwrap();
    assert!(is_claude_import_marked(dir.path()));
}

#[test]
fn merge_paths_creates_section() {
    let mut table = TomlMap::new();
    let count = merge_paths(&mut table, "extra_skill_dirs", &["/a", "/b"]).unwrap();
    assert_eq!(count, 2);

    let Some(arr) = table
        .get("paths")
        .and_then(|p| p.get("extra_skill_dirs"))
        .and_then(|a| a.as_array())
    else {
        panic!("expected extra_skill_dirs: {table:?}");
    };
    let [a0, a1] = arr.as_slice() else {
        panic!("expected two dirs: {arr:?}");
    };
    assert_eq!(a0.as_str(), Some("/a"));
    assert_eq!(a1.as_str(), Some("/b"));
}

#[test]
fn merge_paths_dedup_existing() {
    let mut table = TomlMap::new();
    let mut paths = TomlMap::new();
    paths.insert(
        "extra_skill_dirs".into(),
        TomlValue::Array(vec![TomlValue::String("/existing".into())]),
    );
    table.insert("paths".into(), TomlValue::Table(paths));

    let count = merge_paths(&mut table, "extra_skill_dirs", &["/existing", "/new"]).unwrap();
    assert_eq!(count, 1, "existing entry should be deduped");

    let Some(arr) = table
        .get("paths")
        .and_then(|p| p.get("extra_skill_dirs"))
        .and_then(|a| a.as_array())
    else {
        panic!("expected extra_skill_dirs: {table:?}");
    };
    assert_eq!(arr.len(), 2);
}

#[test]
fn apply_items_to_config_writes_path_entries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let items = vec![
        ImportableItem::PathEntry {
            kind: PathKind::Skill,
            path: "/foo/skills".into(),
        },
        ImportableItem::PathEntry {
            kind: PathKind::Rule,
            path: "/bar/rules".into(),
        },
    ];

    let count =
        apply_items_to_config(dir.path(), &path, &items, ImportScope::Global, &no_store).unwrap();
    assert_eq!(count, 2);

    let content = std::fs::read_to_string(&path).unwrap();
    let parsed: TomlValue = toml::from_str(&content).unwrap();
    assert_eq!(
        parsed
            .get("paths")
            .and_then(|p| p.get("extra_skill_dirs"))
            .and_then(|a| a.get(0))
            .and_then(|v| v.as_str()),
        Some("/foo/skills")
    );
    assert_eq!(
        parsed
            .get("paths")
            .and_then(|p| p.get("extra_rule_dirs"))
            .and_then(|a| a.get(0))
            .and_then(|v| v.as_str()),
        Some("/bar/rules")
    );
}

fn project_plan() -> ImportPlan {
    ImportPlan {
        project_items: vec![
            ImportableItem::PathEntry {
                kind: PathKind::Skill,
                path: "/foo/skills".into(),
            },
            ImportableItem::Hook {
                event: "PreToolUse".to_string(),
                matcher: Some("Bash".to_string()),
                command: "echo x".to_string(),
                timeout: None,
            },
        ],
        ..ImportPlan::default()
    }
}

#[test]
fn project_import_writes_the_agent_folder_and_leaves_git_clean() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init(tmp.path()).unwrap();
    let root = super::find_project_root(tmp.path());
    let result = apply_import(&project_plan(), tmp.path()).unwrap();
    assert_eq!(result.project_count, 2);
    let folder = root.join(".mlx-agent");
    assert!(folder.join("config.toml").is_file());
    assert!(
        folder
            .join("hooks")
            .join("imported-from-claude.json")
            .is_file()
    );
    assert!(
        !root.join(".grok").exists(),
        "nothing is written under .grok"
    );
    assert_eq!(
        std::fs::read_to_string(folder.join(".gitignore")).unwrap(),
        "*\n"
    );
    let mut options = git2::StatusOptions::new();
    options.include_untracked(true).recurse_untracked_dirs(true);
    assert!(
        repo.statuses(Some(&mut options)).unwrap().is_empty(),
        "the import leaves git status clean"
    );
}

#[test]
fn project_import_in_the_home_folder_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let error = apply_import_in(&project_plan(), home, Some(home), None, &no_store).unwrap_err();
    assert!(
        matches!(error, crate::MigrationError::NoProjectFolder { .. }),
        "{error}"
    );
    assert!(
        !home.join(".mlx-agent").exists(),
        "the refusal wrote nothing"
    );
}

#[cfg(unix)]
#[test]
fn project_import_replaces_config_symlink_not_referent() {
    let tmp = tempfile::tempdir().unwrap();
    git2::Repository::init(tmp.path()).unwrap();
    let outside = tmp.path().join("outside.toml");
    std::fs::write(&outside, "[paths]\nextra_rule_dirs = [\"/keep\"]\n").unwrap();
    let project_cfg = tmp.path().join(".mlx-agent").join("config.toml");
    std::fs::create_dir_all(project_cfg.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, &project_cfg).unwrap();

    let plan = ImportPlan {
        project_items: vec![ImportableItem::PathEntry {
            kind: PathKind::Skill,
            path: "/foo/skills".into(),
        }],
        ..ImportPlan::default()
    };

    let result = apply_import(&plan, tmp.path()).unwrap();
    assert_eq!(result.project_count, 1);

    assert!(
        !std::fs::symlink_metadata(&project_cfg)
            .unwrap()
            .file_type()
            .is_symlink(),
        "project slot must become a regular file"
    );
    let body = std::fs::read_to_string(&project_cfg).unwrap();
    assert!(body.contains("/foo/skills"), "{body}");
    assert!(body.contains("/keep"), "{body}");
    assert_eq!(
        "[paths]\nextra_rule_dirs = [\"/keep\"]\n",
        std::fs::read_to_string(&outside).unwrap(),
        "external referent must stay untouched"
    );
}

#[cfg(unix)]
#[test]
fn global_import_writes_through_user_config_symlink() {
    let home = tempfile::tempdir().unwrap();
    let outside = home.path().join("dotfiles").join("config.toml");
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    std::fs::write(&outside, "").unwrap();
    let slot = home.path().join("config.toml");
    std::os::unix::fs::symlink(&outside, &slot).unwrap();

    let items = vec![ImportableItem::PathEntry {
        kind: PathKind::Skill,
        path: "/foo/skills".into(),
    }];

    let count =
        apply_items_to_config(home.path(), &slot, &items, ImportScope::Global, &no_store).unwrap();
    assert_eq!(count, 1);

    assert!(
        std::fs::symlink_metadata(&slot)
            .unwrap()
            .file_type()
            .is_symlink(),
        "user slot must stay a symlink"
    );
    let body = std::fs::read_to_string(&outside).unwrap();
    assert!(body.contains("/foo/skills"), "{body}");
}

/// For imports with no MCP value to store: opening the store fails the test.
fn no_store() -> Result<xai_grok_secrets::CredentialStore, xai_grok_secrets::SecretsError> {
    panic!("the store must not be opened")
}

const SENTINEL: &str = "sk-import-sentinel-8d04";

fn file_store(home: &std::path::Path) -> xai_grok_secrets::CredentialStore {
    xai_grok_secrets::open_at(home, xai_grok_config::CredentialStoreSetting::File).unwrap()
}

fn mcp_item(name: &str, toml_text: &str) -> ImportableItem {
    ImportableItem::McpServer {
        name: name.to_owned(),
        config: Box::new(toml::from_str(toml_text).unwrap()),
    }
}

fn entry_value(content: &str, server: &str, field: &str, key: &str) -> String {
    let parsed: TomlValue = toml::from_str(content).unwrap();
    parsed
        .get("mcp_servers")
        .and_then(|s| s.get(server))
        .and_then(|s| s.get(field))
        .and_then(|f| f.get(key))
        .and_then(TomlValue::as_str)
        .unwrap_or_else(|| panic!("no {server}.{field}.{key} in {content}"))
        .to_owned()
}

#[test]
fn imported_mcp_values_are_stored_and_config_gets_refs() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    let items = vec![
        mcp_item(
            "gh",
            &format!(
                "command = \"npx\"\nargs = [\"srv\"]\n[env]\nTOKEN = \"{SENTINEL}\"\nFROM_ENV = \"${{HOME}}\"\nEMPTY = \"\"\n"
            ),
        ),
        mcp_item(
            "api",
            &format!(
                "url = \"https://mcp.example.com:8443/mcp\"\n[headers]\nAuthorization = \"Bearer {SENTINEL}\"\n"
            ),
        ),
    ];
    let store_home = tempfile::tempdir().unwrap();
    let open = || Ok(file_store(store_home.path()));
    let count =
        apply_items_to_config(home.path(), &path, &items, ImportScope::Global, &open).unwrap();
    assert_eq!(count, 2);

    let content = std::fs::read_to_string(&path).unwrap();
    assert!(!content.contains(SENTINEL), "{content}");
    assert_eq!(entry_value(&content, "gh", "env", "FROM_ENV"), "${HOME}");
    assert_eq!(entry_value(&content, "gh", "env", "EMPTY"), "");
    let token = entry_value(&content, "gh", "env", "TOKEN");
    let auth = entry_value(&content, "api", "headers", "Authorization");
    assert!(token.starts_with("secret:mcp.gh.env.TOKEN."), "{token}");
    assert!(
        auth.starts_with("secret:mcp.api.header.Authorization."),
        "{auth}"
    );

    let credentials = file_store(store_home.path()).load().unwrap();
    assert_eq!(credentials.values.len(), 2);
    let stored = |secret_ref: &str| {
        credentials
            .values
            .get(secret_ref.trim_start_matches("secret:"))
            .unwrap_or_else(|| panic!("{secret_ref} is not stored"))
    };
    let token_value = stored(&token);
    assert_eq!(token_value.value.as_str(), SENTINEL);
    assert_eq!(
        (token_value.origin.as_str(), token_value.server.as_str()),
        ("user", "gh")
    );
    let gh: xai_grok_config::McpServerConfig =
        toml::from_str("command = \"npx\"\nargs = [\"srv\"]").unwrap();
    assert_eq!(Some(token_value.dest.clone()), gh.secret_dest("gh"));
    let auth_value = stored(&auth);
    assert_eq!(auth_value.value.as_str(), format!("Bearer {SENTINEL}"));
    assert_eq!(auth_value.dest, "url:https://mcp.example.com:8443");
}

/// A `${VAR:-text}` value keeps working only while it is expanded, so the import keeps it as text
/// (the plaintext count reports it) and stores nothing.
#[test]
fn an_imported_value_with_a_fallback_is_kept_as_text() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    let fallback = format!("Bearer ${{T:-{SENTINEL}}}");
    let items = vec![mcp_item(
        "api",
        &format!(
            "url = \"https://mcp.example.com/mcp\"\n[headers]\nAuthorization = \"{fallback}\"\n"
        ),
    )];
    let count =
        apply_items_to_config(home.path(), &path, &items, ImportScope::Global, &no_store).unwrap();
    assert_eq!(count, 1);

    let content = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        entry_value(&content, "api", "headers", "Authorization"),
        fallback
    );
    let config: xai_grok_config::McpServerConfig = toml::from_str(&format!(
        "url = \"https://mcp.example.com/mcp\"\n[headers]\nAuthorization = \"{fallback}\"\n"
    ))
    .unwrap();
    assert!(
        config
            .configured_values()
            .iter()
            .any(|value| value.name == "Authorization" && value.plaintext)
    );
}

/// `PATH` is set in every test process, so the server would get its value in place of `$PATH`.
#[test]
fn an_imported_value_naming_a_set_variable_is_kept_as_text() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    let items = vec![mcp_item(
        "api",
        "url = \"https://mcp.example.com/mcp\"\n[headers]\nX-Key = \"key-$PATH\"\n",
    )];
    let count =
        apply_items_to_config(home.path(), &path, &items, ImportScope::Global, &no_store).unwrap();
    assert_eq!(count, 1);

    let content = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        entry_value(&content, "api", "headers", "X-Key"),
        "key-$PATH"
    );
}

/// An imported value is read with one `$VAR` pass, as the server reads it: `Bearer $TOKEN` names a
/// variable and stays text, and `$$` is one `$` in the stored value.
#[test]
fn an_imported_bearer_variable_stays_text_and_an_escape_is_stored_once() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    let items = vec![mcp_item(
        "api",
        &format!(
            "url = \"https://mcp.example.com/mcp\"\n[headers]\nAuthorization = \"Bearer $TOKEN\"\nX-Key = \"a$${SENTINEL}\"\n"
        ),
    )];
    let store_home = tempfile::tempdir().unwrap();
    let open = || Ok(file_store(store_home.path()));
    apply_items_to_config(home.path(), &path, &items, ImportScope::Global, &open).unwrap();

    let content = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        entry_value(&content, "api", "headers", "Authorization"),
        "Bearer $TOKEN"
    );
    let key = entry_value(&content, "api", "headers", "X-Key");
    let credentials = file_store(store_home.path()).load().unwrap();
    let stored: Vec<&str> = credentials
        .values
        .values()
        .map(|value| value.value.as_str())
        .collect();
    assert_eq!(vec![format!("a${SENTINEL}").as_str()], stored);
    assert!(
        credentials
            .values
            .contains_key(key.trim_start_matches("secret:")),
        "{key}"
    );
}

#[test]
fn a_project_import_binds_values_to_the_project_root() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join(".mlx-agent");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("config.toml");
    let items = vec![mcp_item(
        "gh",
        &format!("command = \"npx\"\n[env]\nTOKEN = \"{SENTINEL}\"\n"),
    )];
    let store_home = tempfile::tempdir().unwrap();
    let open = || Ok(file_store(store_home.path()));
    apply_items_to_config(root.path(), &path, &items, ImportScope::Project, &open).unwrap();

    let credentials = file_store(store_home.path()).load().unwrap();
    let origins: Vec<&str> = credentials
        .values
        .values()
        .map(|value| value.origin.as_str())
        .collect();
    let canonical = dunce::canonicalize(root.path()).unwrap();
    assert_eq!(vec![format!("project:{}", canonical.display())], origins);
}

#[test]
fn an_existing_server_is_kept_and_the_store_never_opened() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    std::fs::write(&path, "[mcp_servers.gh]\ncommand = \"mine\"\n").unwrap();
    let items = vec![mcp_item(
        "gh",
        &format!("command = \"npx\"\n[env]\nTOKEN = \"{SENTINEL}\"\n"),
    )];
    let count =
        apply_items_to_config(home.path(), &path, &items, ImportScope::Global, &no_store).unwrap();
    assert_eq!(count, 0);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "[mcp_servers.gh]\ncommand = \"mine\"\n"
    );
}

#[test]
fn a_store_that_cannot_open_fails_the_import_before_any_write() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    std::fs::write(&path, "keep = 1\n").unwrap();
    let items = vec![mcp_item(
        "gh",
        &format!("command = \"npx\"\n[env]\nTOKEN = \"{SENTINEL}\"\n"),
    )];
    let open = || Err(xai_grok_secrets::SecretsError::Locked);
    let err =
        apply_items_to_config(home.path(), &path, &items, ImportScope::Global, &open).unwrap_err();
    assert!(matches!(err, crate::MigrationError::Secrets(_)), "{err}");
    assert!(!err.to_string().contains(SENTINEL), "{err}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep = 1\n");
}

#[test]
fn a_failed_config_write_takes_the_stored_values_out_again() {
    let store_home = tempfile::tempdir().unwrap();
    let open = || Ok(file_store(store_home.path()));
    let secret_ref = xai_grok_secrets::new_ref(
        "gh",
        xai_grok_config::mcp_servers::SecretRefKind::Env,
        "TOKEN",
    )
    .unwrap();
    let staged = vec![super::StagedValue {
        secret_ref,
        value: xai_grok_secrets::Zeroizing::new(SENTINEL.to_owned()),
        server: "gh".to_owned(),
        dest: "cmd:x".to_owned(),
    }];
    let stored_during_publish = std::cell::Cell::new(0);
    let err = store_then_publish(&open, Some("user"), staged, &|| {
        stored_during_publish.set(file_store(store_home.path()).load().unwrap().values.len());
        Err(crate::MigrationError::NotATable { section: "x" })
    })
    .unwrap_err();
    assert!(matches!(err, crate::MigrationError::NotATable { .. }));
    assert_eq!(
        stored_during_publish.get(),
        1,
        "values are stored before the publish"
    );
    assert!(
        file_store(store_home.path())
            .load()
            .unwrap()
            .values
            .is_empty()
    );
}
