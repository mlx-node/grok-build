use super::*;

#[test]
fn each_name_comes_from_its_highest_precedence_source() {
    let workspace = Workspace::new();
    let project_config = workspace.write(
        ".grok/config.toml",
        "[mcp_servers.mcp-servers-test-shared]\ncommand = \"toml\"\n",
    );
    let mcp_json = workspace.write(
        ".mcp.json",
        r#"{"mcpServers": {
            "mcp-servers-test-shared": {"command": "mcp-json"},
            "mcp-servers-test-plugin": {"command": "mcp-json"},
            "mcp-servers-test-mcp-json": {"command": "mcp-json"}
        }}"#,
    );
    let plugin = workspace.plugin(&[
        r#"{"mcpServers": {
            "mcp-servers-test-shared": {"command": "plugin"},
            "mcp-servers-test-plugin": {"command": "plugin"}
        }}"#,
        r#"{"mcpServers": {"mcp-servers-test-plugin": {"command": "plugin-duplicate"}}}"#,
    ]);

    let resolved = resolved_commands(
        &workspace.sources(vec![project_config], vec![mcp_json.clone()]),
        &[plugin],
    );

    assert_eq!(
        vec![
            (
                "mcp-json".to_owned(),
                "mcp-json".to_owned(),
                McpServerOrigin::McpJson { path: mcp_json }
            ),
            (
                "plugin".to_owned(),
                "plugin".to_owned(),
                McpServerOrigin::Plugin {
                    plugin_name: "acme".to_owned(),
                    path: workspace.path().join("acme"),
                },
            ),
            (
                "shared".to_owned(),
                "toml".to_owned(),
                McpServerOrigin::ConfigToml {
                    path: crate::grok_home().join(crate::USER_CONFIG_FILENAME),
                },
            ),
        ],
        resolved
    );
}

#[test]
fn disabled_toml_definition_hides_lower_precedence_sources() {
    let workspace = Workspace::new();
    let project_config = workspace.write(
        ".grok/config.toml",
        "[mcp_servers.mcp-servers-test-hidden]\ncommand = \"toml\"\nenabled = false\n",
    );
    let mcp_json = workspace.write(
        ".mcp.json",
        r#"{"mcpServers": {"mcp-servers-test-hidden": {"command": "mcp-json"}}}"#,
    );
    let plugin = workspace
        .plugin(&[r#"{"mcpServers": {"mcp-servers-test-hidden": {"command": "plugin"}}}"#]);

    let resolved = resolved_commands(
        &workspace.sources(vec![project_config], vec![mcp_json]),
        &[plugin],
    );

    assert_eq!(Vec::<(String, String, McpServerOrigin)>::new(), resolved);
}

const SERVER_NAME_PREFIX: &str = "mcp-servers-test-";

struct Workspace {
    dir: tempfile::TempDir,
}

impl Workspace {
    fn new() -> Workspace {
        Workspace {
            dir: tempfile::tempdir().expect("create workspace tempdir"),
        }
    }

    fn write(&self, relative: &str, contents: &str) -> PathBuf {
        let path = self.path().join(relative);
        std::fs::create_dir_all(path.parent().expect("workspace file has a parent"))
            .expect("create workspace file parent");
        std::fs::write(&path, contents).expect("write workspace file");
        path
    }

    fn sources(
        &self,
        project_configs: Vec<PathBuf>,
        mcp_json_files: Vec<PathBuf>,
    ) -> McpServerSources {
        let mut compat = CompatConfig::default();
        compat.claude.mcps = false;
        compat.cursor.mcps = false;
        McpServerSources {
            cwd: self.path().to_path_buf(),
            project_configs,
            mcp_json_files,
            compat,
            claude_import: ClaudeImport::NotImported,
        }
    }

    fn plugin(&self, configs: &[&str]) -> PluginMcpServers {
        let root = self.path().join("acme");
        let mcp_config_path = configs
            .first()
            .map(|config| self.write("acme/.mcp.json", config));
        let inline_mcp_servers = configs
            .get(1)
            .map(|config| serde_json::from_str(config).expect("plugin inline config parses"));
        PluginMcpServers {
            plugin_name: "acme".to_owned(),
            id: "user/acme".to_owned(),
            root,
            data_dir: self.path().join("acme-data"),
            scope: McpServerScope::User,
            mcp_config_path,
            inline_mcp_servers,
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }
}

fn resolved_commands(
    sources: &McpServerSources,
    plugins: &[PluginMcpServers],
) -> Vec<(String, String, McpServerOrigin)> {
    let mut resolved: Vec<(String, String, McpServerOrigin)> =
        load_mcp_servers_with_origin(sources, plugins)
            .into_iter()
            .filter_map(|(server, origin)| {
                let acp::McpServer::Stdio(stdio) = server else {
                    return None;
                };
                let name = stdio.name.strip_prefix(SERVER_NAME_PREFIX)?.to_owned();
                Some((name, stdio.command.display().to_string(), origin))
            })
            .collect();
    resolved.sort_by(|a, b| a.0.cmp(&b.0));
    resolved
}

#[test]
fn plugin_inline_stdio_expands_plugin_root() {
    let workspace = Workspace::new();
    let root = workspace.path().join("team-tool");
    let plugin = PluginMcpServers {
        plugin_name: "team-tool".to_owned(),
        id: "user/team-tool".to_owned(),
        root: root.clone(),
        data_dir: workspace.path().join("team-tool-data"),
        scope: McpServerScope::User,
        mcp_config_path: None,
        inline_mcp_servers: Some(serde_json::json!({
            "mcpServers": {
                "echo-mcp": {
                    "command": "python3",
                    "args": ["${GROK_PLUGIN_ROOT}/mcp-echo-server.py"]
                }
            }
        })),
    };

    let servers = load_mcp_servers_with_origin(&workspace.sources(vec![], vec![]), &[plugin]);

    let stdio = servers.iter().find_map(|(server, _)| match server {
        acp::McpServer::Stdio(stdio) if stdio.name == "echo-mcp" => Some(stdio),
        _ => None,
    });
    let Some(stdio) = stdio else {
        panic!("expected a stdio server");
    };
    assert_eq!(
        vec![root.join("mcp-echo-server.py").display().to_string()],
        stdio.args
    );
}

#[test]
fn plugin_inline_direct_map_loads_http_server() {
    let workspace = Workspace::new();
    let plugin = PluginMcpServers {
        plugin_name: "sentry".to_owned(),
        id: "user/sentry".to_owned(),
        root: workspace.path().join("sentry"),
        data_dir: workspace.path().join("sentry-data"),
        scope: McpServerScope::User,
        mcp_config_path: None,
        inline_mcp_servers: Some(serde_json::json!({
            "sentry": { "type": "http", "url": "https://mcp.sentry.dev/mcp" }
        })),
    };

    let servers = load_mcp_servers_with_origin(&workspace.sources(vec![], vec![]), &[plugin]);

    let http = servers.iter().find_map(|(server, _)| match server {
        acp::McpServer::Http(http) if http.name == "sentry" => Some(http),
        _ => None,
    });
    let Some(http) = http else {
        panic!("expected an http server");
    };
    assert_eq!("https://mcp.sentry.dev/mcp", http.url);
}

/// A built stdio server's args and its env, sorted.
type BuiltStdio = (Vec<String>, Vec<(String, String)>);

/// The stdio server `name` (without [`SERVER_NAME_PREFIX`]) as both loaders build it.
fn built_stdio(sources: &McpServerSources, name: &str) -> [BuiltStdio; 2] {
    let full_name = format!("{SERVER_NAME_PREFIX}{name}");
    let pick = |servers: Vec<acp::McpServer>| {
        servers
            .into_iter()
            .find_map(|server| match server {
                acp::McpServer::Stdio(stdio) if stdio.name == full_name => {
                    let mut env: Vec<(String, String)> = stdio
                        .env
                        .into_iter()
                        .map(|variable| (variable.name, variable.value))
                        .collect();
                    env.sort();
                    Some((stdio.args, env))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{full_name} is built"))
    };
    [
        pick(
            load_mcp_servers_with_origin(sources, &[])
                .into_iter()
                .map(|(server, _)| server)
                .collect(),
        ),
        pick(load_mcp_servers(sources)),
    ]
}

/// One `$VAR` pass reads a config.toml server string, as it does a `.mcp.json` one: `$$` is one
/// `$`, never the start of a second reference.
#[test]
fn a_config_toml_dollar_escape_is_read_once() {
    let workspace = Workspace::new();
    let project_config = workspace.write(
        ".grok/config.toml",
        "[mcp_servers.mcp-servers-test-escape]\ncommand = \"c\"\nargs = [\"$$HOME\"]\nenv = { A = \"$$HOME\" }\n",
    );

    let built = built_stdio(&workspace.sources(vec![project_config], vec![]), "escape");

    let expected = (
        vec!["$HOME".to_owned()],
        vec![("A".to_owned(), "$HOME".to_owned())],
    );
    assert_eq!([expected.clone(), expected], built);
}

#[test]
fn an_expanded_value_is_not_expanded_again() {
    const VAR: &str = "MLX_AGENT_TEST_EXPANDED_ONCE_VALUE";
    // SAFETY: no other test reads or writes this variable.
    unsafe { std::env::set_var(VAR, "ab$HOME") };
    let workspace = Workspace::new();
    let project_config = workspace.write(
        ".grok/config.toml",
        &format!(
            "[mcp_servers.mcp-servers-test-once]\ncommand = \"c\"\nargs = [\"${{{VAR}}}\"]\nenv = {{ A = \"${{{VAR}}}\" }}\n"
        ),
    );

    let built = built_stdio(&workspace.sources(vec![project_config], vec![]), "once");

    let expected = (
        vec!["ab$HOME".to_owned()],
        vec![("A".to_owned(), "ab$HOME".to_owned())],
    );
    assert_eq!([expected.clone(), expected], built);
}

/// Only the strings a server build expands are left for it: the OAuth client settings are
/// expanded when the file is read.
#[test]
fn oauth_fields_are_still_expanded_at_load() {
    const VAR: &str = "MLX_AGENT_TEST_OAUTH_CLIENT_ID_AT_LOAD";
    // SAFETY: no other test reads or writes this variable.
    unsafe { std::env::set_var(VAR, "client-from-env") };
    let workspace = Workspace::new();
    let project_config = workspace.write(
        ".grok/config.toml",
        &format!(
            "[mcp_servers.mcp-servers-test-oauth]\nurl = \"https://mcp.example.test/mcp\"\noauth_client_id = \"${{{VAR}}}\"\n\n[mcp_servers.mcp-servers-test-block]\nurl = \"https://block.example.test/mcp\"\noauth = {{ clientId = \"${{{VAR}}}\" }}\n"
        ),
    );

    let (_, oauth) = load_mcp_servers_with_oauth(&workspace.sources(vec![project_config], vec![]));

    for name in ["mcp-servers-test-oauth", "mcp-servers-test-block"] {
        assert_eq!(
            Some("client-from-env"),
            oauth
                .get(name)
                .and_then(|config| config.client_id.as_deref()),
            "{name}"
        );
    }
}
