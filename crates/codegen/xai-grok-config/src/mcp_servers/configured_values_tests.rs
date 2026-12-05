use super::*;
use crate::ClaudeImport;
use crate::compat::CompatConfig;
use crate::mcp_servers::{McpServerSource, http_secret_dest};

const SENTINEL: &str = "sk-sentinel-7f3a9c1e5b";
const REF: &str = "secret:mcp.gh.env.TOKEN.3f9a1c07";

fn kind_and_var(value: &str) -> (ConfiguredValueKind, Option<String>, bool) {
    let described = ConfiguredValue::describe("K", value);
    (described.kind, described.env_var, described.plaintext)
}

#[test]
fn each_value_is_a_ref_a_variable_or_a_literal() {
    use ConfiguredValueKind::{EnvRef, Literal, SecretRef};
    let var = |name: &str| Some(name.to_owned());
    let cases = [
        (REF, (SecretRef, None, false)),
        ("${GITHUB_TOKEN}", (EnvRef, var("GITHUB_TOKEN"), false)),
        ("Bearer $TOKEN", (EnvRef, var("TOKEN"), false)),
        ("${TOKEN:-fallback}", (EnvRef, var("TOKEN"), true)),
        ("Bearer ${TOKEN:-sk-live}", (EnvRef, var("TOKEN"), true)),
        ("${TOKEN:-}", (EnvRef, var("TOKEN"), false)),
        ("${HOME}/${TOKEN:-sk-live}", (EnvRef, var("HOME"), true)),
        ("bearer $T", (EnvRef, var("T"), false)),
        ("Token ${X}", (EnvRef, var("X"), false)),
        ("${A}${B}", (EnvRef, var("A"), false)),
        // Text other than one auth scheme and a space is part of the value.
        ("${HOME}/a and ${OTHER}", (Literal, None, true)),
        ("p@ss$word", (Literal, None, true)),
        ("Splunk ${X}", (Literal, None, true)),
        ("Bearer  $T", (Literal, None, true)),
        ("$1", (Literal, None, true)),
        ("$$TOKEN", (Literal, None, true)),
        ("${}", (Literal, None, true)),
        ("${UNCLOSED", (Literal, None, true)),
        ("costs $ 5", (Literal, None, true)),
        ("", (Literal, None, false)),
        (SENTINEL, (Literal, None, true)),
        // Text around a ref makes the whole value a literal.
        (" secret:mcp.gh.env.TOKEN.3f9a1c07", (Literal, None, true)),
    ];
    for (value, expected) in cases {
        assert_eq!(expected, kind_and_var(value), "{value:?}");
    }
}

/// A value is written as it is exactly when it holds no plain text of its own.
#[test]
fn value_stays_literal_is_the_opposite_of_plaintext() {
    for value in [
        REF,
        "",
        "${GITHUB_TOKEN}",
        "Bearer $TOKEN",
        "bearer $T",
        "${TOKEN:-}",
        "${A}${B}",
        "${TOKEN:-fallback}",
        "Bearer ${TOKEN:-sk-live}",
        "${HOME}/a and ${OTHER}",
        "p@ss$word",
        "pa${ss",
        "Splunk ${X}",
        "Bearer  $T",
        "$1",
        "$$TOKEN",
        "${}",
        "costs $ 5",
        SENTINEL,
    ] {
        assert_eq!(
            !ConfiguredValue::describe("K", value).plaintext,
            crate::mcp_servers::value_stays_literal(value),
            "{value:?}"
        );
    }
}

#[test]
fn a_fallback_is_literal_text_only_when_it_is_not_empty() {
    let has_fallback =
        |value: &str| matches!(ValueClass::of(value), ValueClass::EnvFallback { .. });
    for value in [
        "${TOKEN:-x}",
        "Bearer ${TOKEN:-sk-live}",
        "${HOME}/${TOKEN:-sk-live}",
        "$HOME ${TOKEN:-sk-live}",
        // Expansion reads any name before `:-`, and an unset one takes the fallback.
        "${A.B:-sk-live}",
    ] {
        assert!(has_fallback(value), "{value:?}");
    }
    for value in [
        "",
        "${TOKEN}",
        "${TOKEN:-}",
        "Bearer $TOKEN",
        "${:-sk-live}",
        "$${TOKEN:-sk-live}",
        "${UNCLOSED:-sk-live",
        "sk-live",
    ] {
        assert!(!has_fallback(value), "{value:?}");
    }
}

#[test]
fn a_description_never_holds_the_value() {
    let described = ConfiguredValue::describe("API_KEY", SENTINEL);
    assert!(!format!("{described:?}").contains(SENTINEL));
}

#[test]
fn stdio_env_and_http_headers_are_described_sorted_with_the_bearer_header_last() {
    let stdio: McpServerConfig = toml::from_str(&format!(
        "command = \"gh\"\nenv = {{ Z_TOKEN = \"{SENTINEL}\", A_HOME = \"${{HOME}}\", M_REF = \"{REF}\" }}\n"
    ))
    .expect("stdio config");
    let names: Vec<(String, ConfiguredValueKind)> = stdio
        .configured_values()
        .into_iter()
        .map(|value| (value.name, value.kind))
        .collect();
    assert_eq!(
        vec![
            ("A_HOME".to_owned(), ConfiguredValueKind::EnvRef),
            ("M_REF".to_owned(), ConfiguredValueKind::SecretRef),
            ("Z_TOKEN".to_owned(), ConfiguredValueKind::Literal),
        ],
        names
    );
    assert_eq!(SecretRefKind::Env, stdio.value_ref_kind());

    let http: McpServerConfig = toml::from_str(
        "url = \"https://mcp.example.test/mcp\"\nbearer_token_env_var = \"LINEAR_TOKEN\"\nheaders = { X-Team = \"grok\" }\n",
    )
    .expect("http config");
    let described = http.configured_values();
    assert_eq!(
        vec![
            ConfiguredValue::describe("X-Team", "grok"),
            ConfiguredValue {
                name: "Authorization".to_owned(),
                kind: ConfiguredValueKind::EnvRef,
                env_var: Some("LINEAR_TOKEN".to_owned()),
                secret_ref: None,
                plaintext: false,
            },
        ],
        described
    );
    assert_eq!(SecretRefKind::Header, http.value_ref_kind());
}

fn user_config(effective_config: &str) -> server_list::UserMcpConfig {
    server_list::UserMcpConfig {
        effective_config: toml::from_str(effective_config).expect("user config parses"),
        preferences: McpPreferencesFile::default(),
    }
}

fn sources(cwd: &Path, project_configs: Vec<PathBuf>, mcp_json: Vec<PathBuf>) -> McpServerSources {
    let mut compat = CompatConfig::default();
    compat.claude.mcps = false;
    compat.cursor.mcps = false;
    McpServerSources {
        cwd: cwd.to_path_buf(),
        project_configs,
        mcp_json_files: mcp_json,
        compat,
        claude_import: ClaudeImport::NotImported,
    }
}

/// The values come from the config as written: `${VAR}` stays a variable name, and every
/// definition carries what its refs must be bound to.
#[test]
fn values_are_described_from_the_unexpanded_definition_that_wins_the_merge() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join(".mlx-agent").join("config.toml");
    std::fs::create_dir_all(project.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &project,
        format!(
            "[mcp_servers.gh]\ncommand = \"gh-project\"\nenv = {{ TOKEN = \"{REF}\" }}\n\n[mcp_servers.home]\ncommand = \"home\"\nenv = {{ HOME_DIR = \"${{HOME}}\" }}\n"
        ),
    )
    .expect("write project config");
    let mcp_json = dir.path().join(".mcp.json");
    std::fs::write(
        &mcp_json,
        format!(
            r#"{{"mcpServers":{{"gh":{{"command":"shadowed"}},"linear":{{"type":"http","url":"https://linear.example.test/mcp","headers":{{"X-Api-Key":"{SENTINEL}"}}}}}}}}"#
        ),
    )
    .expect("write .mcp.json");
    let user = user_config(
        r#"
[mcp_servers.gh]
command = "gh-user"
env = { TOKEN = "literal-user" }

[mcp_servers.off]
command = "off"
enabled = false
env = { HOME_DIR = "${HOME}" }
"#,
    );

    let values = user.server_values(
        &sources(dir.path(), vec![project.clone()], vec![mcp_json]),
        &[],
        None,
    );

    let gh = values.get("gh").expect("gh described");
    assert_eq!(
        (
            SecretOrigin::from_source(&McpServerSource::ProjectConfig {
                path: project.clone()
            }),
            Some(crate::mcp_servers::stdio_secret_dest(
                Path::new("gh-project"),
                &[]
            )),
            SecretRefKind::Env,
            vec![ConfiguredValue::describe("TOKEN", REF)],
        ),
        (
            gh.origin.clone(),
            gh.dest.clone(),
            gh.ref_kind,
            gh.values.clone()
        )
    );
    // The loader leaves a server's env as written; it is expanded when the server is built.
    let loaded = crate::load_config_file(&project).expect("project config loads");
    assert_eq!(
        Some("${HOME}"),
        loaded
            .get("mcp_servers")
            .and_then(|servers| servers.get("home"))
            .and_then(|home| home.get("env"))
            .and_then(|env| env.get("HOME_DIR"))
            .and_then(toml::Value::as_str)
    );
    let home = values.get("home").expect("home described");
    assert_eq!(
        vec![ConfiguredValue::describe("HOME_DIR", "${HOME}")],
        home.values
    );
    let off = values
        .get("off")
        .expect("a disabled definition is described");
    assert_eq!(
        vec![ConfiguredValue::describe("HOME_DIR", "${HOME}")],
        off.values
    );
    assert_eq!(
        Some("HOME"),
        off.values
            .first()
            .and_then(|value| value.env_var.as_deref())
    );
    let linear = values.get("linear").expect(".mcp.json server described");
    assert_eq!(
        (
            SecretOrigin::McpJson,
            http_secret_dest("https://linear.example.test/mcp"),
            SecretRefKind::Header,
            vec![ConfiguredValue::describe("X-Api-Key", SENTINEL)],
        ),
        (
            linear.origin.clone(),
            linear.dest.clone(),
            linear.ref_kind,
            linear.values.clone()
        )
    );
    assert!(linear.values.iter().all(|value| value.plaintext));
    assert!(!format!("{values:?}").contains(SENTINEL));
}

#[test]
fn plaintext_values_count_every_literal_written_in_the_agents_own_config_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("project.toml");
    std::fs::write(
        &project,
        format!(
            "[mcp_servers.gh]\ncommand = \"gh\"\nenv = {{ A = \"{SENTINEL}\", B = \"{REF}\", C = \"${{HOME}}\", D = \"\" }}\n"
        ),
    )
    .expect("write project config");
    let user = dir.path().join("user.toml");
    std::fs::write(
        &user,
        format!(
            r#"
[mcp_servers.gh]
command = "gh"
env = {{ A = "{SENTINEL}" }}

[mcp_servers.linear]
url = "https://linear.example.test/mcp"
enabled = false
headers = {{ X-Api-Key = "{SENTINEL}", X-Team = "grok", Authorization = "Bearer ${{T:-{SENTINEL}}}" }}
"#
        ),
    )
    .expect("write user config");
    let missing = dir.path().join("missing.toml");

    // Project A; user A (shadowed by the project) and linear's two headers (disabled), and
    // linear's fallback text.
    assert_eq!(
        5,
        plaintext_values_in([project.as_path(), user.as_path(), missing.as_path()])
    );
}

/// The target is the command and args, or the URL, as the file has them: a `${VAR}` set to a
/// secret stays a variable name, for config.toml and for other tools' files alike.
#[test]
fn targets_are_described_as_written() {
    const VAR: &str = "MLX_AGENT_TEST_WRITTEN_TARGET_TOKEN";
    // SAFETY: no other test reads or writes this variable.
    unsafe { std::env::set_var(VAR, "tok-sentinel") };
    let dir = tempfile::tempdir().expect("tempdir");
    let mcp_json = dir.path().join(".mcp.json");
    std::fs::write(
        &mcp_json,
        format!(
            r#"{{"mcpServers":{{"linear":{{"url":"https://l.example/mcp?key=${{{VAR}}}"}}}}}}"#
        ),
    )
    .expect("write .mcp.json");
    let user = user_config(&format!(
        "[mcp_servers.gh]\ncommand = \"gh\"\nargs = [\"--t\", \"${{{VAR}}}\"]\n"
    ));

    let values = user.server_values(&sources(dir.path(), Vec::new(), vec![mcp_json]), &[], None);

    assert_eq!(
        (
            Some(WrittenTarget::Command {
                command: "gh".to_owned(),
                args: vec!["--t".to_owned(), format!("${{{VAR}}}")],
            }),
            Some(WrittenTarget::Url(format!(
                "https://l.example/mcp?key=${{{VAR}}}"
            ))),
        ),
        (
            values.get("gh").map(|gh| gh.target.clone()),
            values.get("linear").map(|linear| linear.target.clone()),
        )
    );
    assert!(!format!("{values:?}").contains("tok-sentinel"));
}
