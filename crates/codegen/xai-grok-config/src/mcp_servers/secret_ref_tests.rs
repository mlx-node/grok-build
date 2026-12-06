use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use xai_acp_lib::acp;

use super::*;
use crate::compat::CompatConfig;
use crate::mcp_servers::server_list::UserMcpConfig;
use crate::mcp_servers::{McpServerScope, McpServerSources, PluginMcpServers};
use crate::{ClaudeImport, McpPreferencesFile};

const REF: &str = "secret:mcp.github.env.GITHUB_TOKEN.3f9a1c07";

#[test]
fn a_whole_value_ref_parses_into_its_parts_and_back() {
    let parsed = SecretRef::parse(REF).expect("valid ref");

    assert_eq!(
        (
            "github",
            SecretRefKind::Env,
            "GITHUB_TOKEN",
            "mcp.github.env.GITHUB_TOKEN.3f9a1c07".to_owned(),
            REF.to_owned(),
        ),
        (
            parsed.server(),
            parsed.kind(),
            parsed.name(),
            parsed.id(),
            parsed.to_string(),
        )
    );
    for (value, kind) in [
        (
            "secret:mcp.linear.header.X-Api-Key.a1b2c3d4",
            SecretRefKind::Header,
        ),
        (
            "secret:mcp.my_srv-2.oauth.client.00000000",
            SecretRefKind::Oauth,
        ),
    ] {
        assert_eq!(
            Some(kind),
            SecretRef::parse(value).map(|r| r.kind()),
            "{value}"
        );
    }
}

#[test]
fn anything_but_a_whole_ref_is_a_literal() {
    for value in [
        "",
        "secret:",
        "secret:mcp",
        " secret:mcp.github.env.GITHUB_TOKEN.3f9a1c07",
        "secret:mcp.github.env.GITHUB_TOKEN.3f9a1c07 ",
        "Bearer secret:mcp.github.env.GITHUB_TOKEN.3f9a1c07",
        "${secret:mcp.github.env.GITHUB_TOKEN.3f9a1c07}",
        "SECRET:mcp.github.env.GITHUB_TOKEN.3f9a1c07",
        "secret:vault.github.env.GITHUB_TOKEN.3f9a1c07",
        "secret:mcp.github.file.GITHUB_TOKEN.3f9a1c07",
        "secret:mcp.github.env.GITHUB_TOKEN.3F9A1C07",
        "secret:mcp.github.env.GITHUB_TOKEN.3f9a1c0",
        "secret:mcp.github.env.GITHUB_TOKEN.3f9a1c070",
        "secret:mcp.github.env.GITHUB_TOKEN.3f9a1c0g",
        "secret:mcp.github.env.GITHUB_TOKEN.3f9a1c07.extra",
        "secret:mcp..env.GITHUB_TOKEN.3f9a1c07",
        "secret:mcp.github.env..3f9a1c07",
        "secret:mcp.git.hub.env.GITHUB_TOKEN.3f9a1c07",
        "secret:mcp.github.env.GITHUB.TOKEN.3f9a1c07",
        "secret:mcp.github.env.$TOKEN.3f9a1c07",
        "secret:mcp.git hub.env.GITHUB_TOKEN.3f9a1c07",
        "secret:mcp.github.env.GITHUB_TOKEN.3f9a1c07\n",
    ] {
        assert_eq!(None, SecretRef::parse(value), "{value:?}");
    }
}

#[test]
fn mcp_and_model_refs_never_parse_as_each_other() {
    use crate::model_keys::ModelKeyRef;
    for model_ref in [
        "secret:model_providers.gw.api_key.1a2b3c4d",
        "secret:model.gpt-5_1.api_key.0f9e8d7c",
    ] {
        assert!(ModelKeyRef::parse(model_ref).is_some(), "{model_ref}");
        assert_eq!(None, SecretRef::parse(model_ref), "{model_ref}");
    }
    assert_eq!(None, ModelKeyRef::parse(REF));
    assert_eq!(
        None,
        ModelKeyRef::parse("secret:mcp.gw.api_key.1a2b3c4d"),
        "an MCP namespace is never a model table"
    );
}

#[test]
fn a_new_ref_round_trips_and_refuses_names_a_ref_cannot_hold() {
    let made = SecretRef::new("github", SecretRefKind::Env, "GITHUB_TOKEN", 0x3f9a_1c07)
        .expect("valid words");
    assert_eq!(REF, made.to_string());
    assert_eq!(Some(made), SecretRef::parse(REF));
    let small = SecretRef::new("s", SecretRefKind::Header, "X-Api-Key", 7).expect("valid");
    assert_eq!("secret:mcp.s.header.X-Api-Key.00000007", small.to_string());
    for (server, name) in [
        ("git.hub", "TOKEN"),
        ("", "TOKEN"),
        ("github", "X.Api"),
        ("github", "TOK EN"),
        ("github", "$TOKEN"),
        ("github", ""),
    ] {
        assert_eq!(
            None,
            SecretRef::new(server, SecretRefKind::Env, name, 1),
            "{server:?} {name:?}"
        );
    }
}

#[test]
fn only_values_with_nothing_secret_in_them_stay_literal() {
    for literal in ["", "${HOME}", "$HOME", "Bearer ${TOKEN}", "${TOKEN:-}", REF] {
        assert!(value_stays_literal(literal), "{literal:?}");
    }
    for secret in [
        "ghp_abc",
        "Bearer xyz",
        // Text around a variable is a value of its own.
        "prefix-${TOKEN}",
        "pa${ss",
        " secret:mcp.github.env.T.00000000",
        // The fallback text is used when the variable is unset: it is a value of its own.
        "${TOKEN:-x}",
        "Bearer ${TOKEN:-sk-live-123}",
    ] {
        assert!(!value_stays_literal(secret), "{secret:?}");
    }
}

#[test]
fn a_config_destination_matches_the_one_computed_at_spawn() {
    let http: crate::McpServerConfig =
        toml::from_str(r#"url = "https://mcp.example.com/mcp""#).expect("http config");
    assert_eq!(
        Some("url:https://mcp.example.com:443".to_owned()),
        http.secret_dest("api")
    );
    let stdio: crate::McpServerConfig = toml::from_str(
        r#"command = "npx"
args = ["-y", "srv"]
env = { TOKEN = "x" }"#,
    )
    .expect("stdio config");
    let spawned = stdio.to_acp_mcp_server("gh").expect("enabled");
    assert_eq!(secret_dest(&spawned), stdio.secret_dest("gh"));
    assert_eq!(
        Some(stdio_secret_dest(
            Path::new("npx"),
            &["-y".to_owned(), "srv".to_owned()]
        )),
        stdio.secret_dest("gh")
    );
    let needs_setup: crate::McpServerConfig = toml::from_str(
        r#"url = "https://{{region}}.example.com"
[setup]
fields = []
"#,
    )
    .expect("setup config");
    assert_eq!(None, needs_setup.secret_dest("s"));
}

/// A ref has no `$`, so the `${VAR}` pass leaves it as it is and never resolves anything in it.
#[test]
fn env_expansion_leaves_a_ref_untouched() {
    assert_eq!(REF, crate::expand_env_vars_in_string(REF));
}

#[test]
fn only_agent_config_and_plugins_have_a_store_origin() {
    let project = tempfile::tempdir().expect("project dir");
    let config = project.path().join(".mlx-agent").join("config.toml");
    let root = dunce::canonicalize(project.path()).expect("canonical project");
    let cases = [
        (
            McpServerSource::UserConfig {
                path: PathBuf::from("/u/.mlx-agent/config.toml"),
            },
            SecretOrigin::UserToml,
            Some("user".to_owned()),
        ),
        (
            McpServerSource::ProjectConfig {
                path: config.clone(),
            },
            SecretOrigin::ProjectToml { root: root.clone() },
            Some(format!("project:{}", root.display())),
        ),
        (
            McpServerSource::Plugin {
                plugin_name: "acme".to_owned(),
                id: "user/0a1b2c3d/acme".to_owned(),
                path: PathBuf::from("/plugins/acme"),
                scope: McpServerScope::User,
            },
            SecretOrigin::Plugin {
                id: "user/0a1b2c3d/acme".to_owned(),
                root: PathBuf::from("/plugins/acme"),
            },
            Some("plugin:user/0a1b2c3d/acme".to_owned()),
        ),
        (
            McpServerSource::McpJson {
                path: PathBuf::from("/repo/.mcp.json"),
            },
            SecretOrigin::McpJson,
            None,
        ),
        (
            McpServerSource::ClaudeUser {
                path: PathBuf::from("/u/.claude.json"),
            },
            SecretOrigin::ClaudeJson,
            None,
        ),
        (
            McpServerSource::ClaudeProject {
                path: PathBuf::from("/u/.claude.json"),
            },
            SecretOrigin::ClaudeJson,
            None,
        ),
        (
            McpServerSource::CursorUser {
                path: PathBuf::from("/u/.cursor/mcp.json"),
            },
            SecretOrigin::Cursor,
            None,
        ),
        (
            McpServerSource::CursorProject {
                path: PathBuf::from("/repo/.cursor/mcp.json"),
            },
            SecretOrigin::Cursor,
            None,
        ),
        (McpServerSource::Client, SecretOrigin::Client, None),
    ];

    for (source, origin, store_key) in cases {
        let built = SecretOrigin::from_source(&source);
        assert_eq!(
            (&origin, store_key),
            (&built, built.store_key()),
            "{source:?}"
        );
    }
}

#[test]
fn an_http_destination_is_scheme_host_and_port() {
    let cases = [
        (
            "https://API.example.com/mcp?x=1",
            Some("url:https://api.example.com:443"),
        ),
        (
            "https://api.example.com:443/other",
            Some("url:https://api.example.com:443"),
        ),
        (
            "http://api.example.com/mcp",
            Some("url:http://api.example.com:80"),
        ),
        (
            "https://api.example.com:8443/mcp",
            Some("url:https://api.example.com:8443"),
        ),
        (
            "https://user:pw@api.example.com/mcp",
            Some("url:https://api.example.com:443"),
        ),
        ("not a url", None),
        ("file:///tmp/x", None),
    ];
    for (url, dest) in cases {
        assert_eq!(dest.map(str::to_owned), http_secret_dest(url), "{url}");
    }
}

#[test]
fn a_stdio_destination_changes_with_the_command_or_any_argument() {
    let dest = |command: &str, args: &[&str]| {
        stdio_secret_dest(
            Path::new(command),
            &args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>(),
        )
    };
    let base = dest("npx", &["-y", "@github/mcp"]);

    assert!(base.starts_with("cmd:"), "{base}");
    assert_eq!(base, dest("npx", &["-y", "@github/mcp"]));
    for other in [
        dest("npx", &["-y", "@github/mcp", "--evil"]),
        dest("npx", &["-y", "@github/mcp2"]),
        dest("npx", &["-y @github/mcp"]),
        dest("npx", &["@github/mcp", "-y"]),
        dest("node", &["-y", "@github/mcp"]),
        dest("npx-y", &["@github/mcp"]),
    ] {
        assert_ne!(base, other);
    }
}

#[test]
fn secret_dest_follows_the_transport() {
    let stdio = acp::McpServer::Stdio(acp::McpServerStdio::new("s", "cmd").args(vec!["a".into()]));
    let http = acp::McpServer::Http(acp::McpServerHttp::new("h", "https://h.example/mcp"));
    let sse = acp::McpServer::Sse(acp::McpServerSse::new("e", "https://h.example/sse"));

    assert_eq!(
        Some(stdio_secret_dest(Path::new("cmd"), &["a".to_owned()])),
        secret_dest(&stdio)
    );
    assert_eq!(http_secret_dest("https://h.example/"), secret_dest(&http));
    assert_eq!(http_secret_dest("https://h.example/"), secret_dest(&sse));
}

#[test]
fn a_relative_command_path_has_no_destination() {
    let stdio = |command: &str| acp::McpServer::Stdio(acp::McpServerStdio::new("s", command));
    let mut relative = vec!["./server", "bin/server", "../x/server"];
    if cfg!(windows) {
        relative.extend([".\\server", "bin\\server", "C:server"]);
    }
    for command in relative {
        assert_eq!(None, secret_dest(&stdio(command)), "{command}");
    }
    let absolute = if cfg!(windows) {
        "C:\\tools\\server.exe"
    } else {
        "/usr/local/bin/server"
    };
    for command in ["npx", absolute] {
        assert_eq!(
            Some(stdio_secret_dest(Path::new(command), &[])),
            secret_dest(&stdio(command)),
            "{command}"
        );
    }
}

#[test]
fn has_secret_refs_sees_only_whole_value_refs() {
    let with_env = |value: &str| {
        acp::McpServer::Stdio(
            acp::McpServerStdio::new("s", "cmd").env(vec![acp::EnvVariable::new("T", value)]),
        )
    };
    let with_header = |value: &str| {
        acp::McpServer::Http(
            acp::McpServerHttp::new("h", "https://h.example/mcp")
                .headers(vec![acp::HttpHeader::new("X-Api-Key", value)]),
        )
    };

    assert!(has_secret_refs(&with_env(REF)));
    assert!(has_secret_refs(&with_header(REF)));
    assert!(!has_secret_refs(&with_env(&format!("x{REF}"))));
    assert!(!has_secret_refs(&with_header("literal")));
}

#[test]
fn config_ref_places_come_from_the_value_before_expansion() {
    let config: crate::McpServerConfig = toml::from_str(&format!(
        r#"
command = "srv"
env = {{ TOKEN = "{REF}", HOME_DIR = "${{HOME}}", PLAIN = "x", VIA_VAR = "${{REF_IN_VAR}}" }}
"#
    ))
    .expect("stdio config");

    assert_eq!(
        BTreeSet::from([RefPlace::Value("TOKEN".to_owned())]),
        config.secret_ref_places()
    );
}

/// A config.toml `TOKEN = "${VAR}"` whose variable holds a ref is expanded to that text when the
/// server is built, after the ref keys were read from the definition as written.
#[test]
fn a_config_toml_variable_that_holds_a_ref_stays_literal() {
    const VAR: &str = "MLX_AGENT_TEST_SECRET_REF_IN_CONFIG_TOML_VAR";
    const VIA_VAR: &str = "secret:mcp.gh.env.TOKEN.3f9a1c07";
    const DIRECT: &str = "secret:mcp.gh.env.DIRECT.0badc0de";
    // SAFETY: no other test reads or writes this variable.
    unsafe { std::env::set_var(VAR, VIA_VAR) };
    let workspace = tempfile::tempdir().expect("workspace");
    let config = workspace.path().join(".mlx-agent").join("config.toml");
    std::fs::create_dir_all(config.parent().expect("parent")).expect("agent folder");
    std::fs::write(
        &config,
        format!(
            "[mcp_servers.gh]\ncommand = \"gh\"\nenv = {{ TOKEN = \"${{{VAR}}}\", DIRECT = \"{DIRECT}\" }}\n"
        ),
    )
    .expect("project config");
    let user = UserMcpConfig {
        effective_config: toml::Value::Table(toml::map::Map::new()),
        preferences: McpPreferencesFile::default(),
    };

    let list = user.session_servers_at(
        &sources(workspace.path(), vec![config]),
        &[],
        Vec::new(),
        Some(workspace.path()),
    );

    let [entry] = list.as_slice() else {
        panic!("one server: {list:?}");
    };
    let acp::McpServer::Stdio(stdio) = &entry.server else {
        panic!("stdio server");
    };
    assert!(
        stdio
            .env
            .iter()
            .any(|variable| variable.name == "TOKEN" && variable.value == VIA_VAR),
        "the variable expanded to a ref"
    );
    assert_eq!(
        BTreeSet::from([RefPlace::Value("DIRECT".to_owned())]),
        entry.secrets.ref_places
    );
}

#[test]
fn a_client_copy_takes_the_agent_origin_only_when_it_is_the_same_definition() {
    let workspace = tempfile::tempdir().expect("workspace");
    let user = UserMcpConfig {
        effective_config: toml::from_str(&format!(
            r#"
[mcp_servers.github]
command = "npx"
args = ["-y", "@github/mcp"]
env = {{ GITHUB_TOKEN = "{REF}" }}

[mcp_servers.linear]
command = "npx"
args = ["linear"]
env = {{ LINEAR_TOKEN = "secret:mcp.linear.env.LINEAR_TOKEN.0badc0de" }}
"#
        ))
        .expect("user config"),
        preferences: McpPreferencesFile::default(),
    };
    let sources = sources(workspace.path(), Vec::new());
    let github = stdio_with_env("github", &["-y", "@github/mcp"], &[("GITHUB_TOKEN", REF)]);
    let linear_extra_arg = stdio_with_env(
        "linear",
        &["linear", "--extra"],
        &[(
            "LINEAR_TOKEN",
            "secret:mcp.linear.env.LINEAR_TOKEN.0badc0de",
        )],
    );

    let list = user.session_servers_at(
        &sources,
        &[],
        vec![github.clone(), linear_extra_arg.clone()],
        Some(workspace.path()),
    );

    let user_binding = SecretBinding {
        origin: SecretOrigin::UserToml,
        ref_places: BTreeSet::from([RefPlace::Value("GITHUB_TOKEN".to_owned())]),
    };
    let client_binding = SecretBinding {
        origin: SecretOrigin::Client,
        ref_places: BTreeSet::new(),
    };
    assert_eq!(
        vec![("github", user_binding.clone()), ("linear", client_binding),],
        list.iter()
            .map(|entry| (mcp_server_name(&entry.server), entry.secrets.clone()))
            .collect::<Vec<_>>()
    );

    let agent_only = user.session_servers_at(&sources, &[], Vec::new(), Some(workspace.path()));
    let bindings = SecretBindings::new(agent_only);
    assert_eq!(Some(&user_binding), bindings.binding_for(&github));
    assert_eq!(None, bindings.binding_for(&linear_extra_arg));
    let mut extra_env = github.clone();
    if let acp::McpServer::Stdio(stdio) = &mut extra_env {
        stdio.env.push(acp::EnvVariable::new("EXTRA", "1"));
    }
    assert_eq!(None, bindings.binding_for(&extra_env));
    assert_eq!(
        None,
        bindings.binding_for(&stdio_with_env("unknown", &[], &[("T", REF)]))
    );
}

#[test]
fn project_and_plugin_definitions_carry_their_own_origin() {
    let workspace = tempfile::tempdir().expect("workspace");
    let config = workspace.path().join(".mlx-agent").join("config.toml");
    std::fs::create_dir_all(config.parent().expect("parent")).expect("agent folder");
    std::fs::write(
        &config,
        format!(
            "[mcp_servers.proj]\nurl = \"https://proj.example/mcp\"\nheaders = {{ X-Api-Key = \"{}\" }}\n",
            "secret:mcp.proj.header.X-Api-Key.a1b2c3d4"
        ),
    )
    .expect("project config");
    let plugin = PluginMcpServers {
        plugin_name: "acme".to_owned(),
        id: "user/0a1b2c3d/acme".to_owned(),
        root: workspace.path().join("acme"),
        data_dir: workspace.path().join("acme-data"),
        scope: McpServerScope::User,
        mcp_config_path: None,
        inline_mcp_servers: Some(serde_json::json!({
            "acme-srv": { "command": "acme", "env": { "K": "secret:mcp.acme-srv.env.K.12345678" } }
        })),
    };
    let user = UserMcpConfig {
        effective_config: toml::Value::Table(toml::map::Map::new()),
        preferences: McpPreferencesFile::default(),
    };

    let list = user.session_servers_at(
        &sources(workspace.path(), vec![config]),
        &[plugin],
        Vec::new(),
        Some(workspace.path()),
    );

    let root = dunce::canonicalize(workspace.path()).expect("canonical root");
    assert_eq!(
        vec![
            (
                "acme-srv",
                SecretBinding {
                    origin: SecretOrigin::Plugin {
                        id: "user/0a1b2c3d/acme".to_owned(),
                        root: workspace.path().join("acme"),
                    },
                    ref_places: BTreeSet::from([RefPlace::Value("K".to_owned())]),
                }
            ),
            (
                "proj",
                SecretBinding {
                    origin: SecretOrigin::ProjectToml { root },
                    ref_places: BTreeSet::from([RefPlace::Value("X-Api-Key".to_owned())]),
                }
            ),
        ],
        list.iter()
            .map(|entry| (mcp_server_name(&entry.server), entry.secrets.clone()))
            .collect::<Vec<_>>()
    );
}

fn sources(cwd: &Path, project_configs: Vec<PathBuf>) -> McpServerSources {
    let mut compat = CompatConfig::default();
    compat.claude.mcps = false;
    compat.cursor.mcps = false;
    McpServerSources {
        cwd: cwd.to_path_buf(),
        project_configs,
        mcp_json_files: Vec::new(),
        compat,
        claude_import: ClaudeImport::NotImported,
    }
}

fn stdio_with_env(name: &str, args: &[&str], env: &[(&str, &str)]) -> acp::McpServer {
    acp::McpServer::Stdio(
        acp::McpServerStdio::new(name, "npx")
            .args(args.iter().map(|arg| (*arg).to_owned()).collect())
            .env(
                env.iter()
                    .map(|&(name, value)| acp::EnvVariable::new(name, value))
                    .collect(),
            ),
    )
}

#[test]
fn arg_and_query_refs_parse_with_their_kinds() {
    let arg = SecretRef::parse("secret:mcp.x.arg.2.0a1b2c3d").expect("an arg ref");
    let query = SecretRef::parse("secret:mcp.x.query.api_key.0a1b2c3d").expect("a query ref");

    assert_eq!(
        (SecretRefKind::Arg, "2", SecretRefKind::Query, "api_key"),
        (arg.kind(), arg.name(), query.kind(), query.name())
    );
}

#[test]
fn has_secret_refs_sees_an_arg_ref_and_a_query_ref() {
    let stdio = acp::McpServer::Stdio(acp::McpServerStdio::new("pg", "postgres-mcp").args(vec![
        "--dsn".to_owned(),
        "secret:mcp.pg.arg.2.1f2e3d4c".to_owned(),
    ]));
    let http = acp::McpServer::Http(acp::McpServerHttp::new(
        "search",
        "https://api.example.com/mcp?api_key=secret:mcp.search.query.api_key.9a8b7c6d&region=eu",
    ));
    let embedded = acp::McpServer::Stdio(
        acp::McpServerStdio::new("pg", "postgres-mcp")
            .args(vec!["--k=secret:mcp.pg.arg.1.1f2e3d4c".to_owned()]),
    );
    let encoded = acp::McpServer::Http(acp::McpServerHttp::new(
        "search",
        "https://api.example.com/mcp?api_key=secret%3Amcp.search.query.api_key.9a8b7c6d",
    ));

    assert!(has_secret_refs(&stdio));
    assert!(has_secret_refs(&http));
    assert!(
        !has_secret_refs(&embedded),
        "a ref inside an argument is text"
    );
    assert!(!has_secret_refs(&encoded), "a percent-encoded ref is text");
}

#[test]
fn an_http_dest_ignores_query_and_its_refs() {
    let server = acp::McpServer::Http(acp::McpServerHttp::new(
        "h",
        "https://h:8443/mcp?key=secret:mcp.h.query.key.0a1b2c3d",
    ));

    assert_eq!(Some("url:https://h:8443".to_owned()), secret_dest(&server));
}
