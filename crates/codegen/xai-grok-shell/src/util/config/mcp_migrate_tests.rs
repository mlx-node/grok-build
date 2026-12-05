use std::cell::Cell;
use std::path::PathBuf;

use super::*;
use xai_grok_secrets::Credentials;

const TOKEN: &str = "ghp_migrate_SENTINEL_7f3a";
const API_KEY: &str = "lin_api_migrate_SENTINEL_2b9c";

const CONFIG: &str = r#"# my servers
[mcp_servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
# the token
env = { GITHUB_TOKEN = "ghp_migrate_SENTINEL_7f3a", HOME_DIR = "${HOME}", EMPTY = "" }

[mcp_servers.linear]
url = "https://mcp.linear.app/mcp"
enabled = false

[mcp_servers.linear.headers]
X-Api-Key = "lin_api_migrate_SENTINEL_2b9c" # inline comment
Authorization = "Bearer $LINEAR_TOKEN"
"#;

struct Home {
    dir: tempfile::TempDir,
    _env: xai_grok_test_support::EnvGuard,
}

impl Home {
    fn new() -> Home {
        let dir = tempfile::tempdir().unwrap();
        let env = xai_grok_test_support::EnvGuard::set("GROK_HOME", dir.path());
        Home { dir, _env: env }
    }

    fn config(&self) -> PathBuf {
        self.dir.path().join("config.toml")
    }

    fn write(&self, text: &str) {
        std::fs::write(self.config(), text).unwrap();
    }

    fn text(&self) -> String {
        std::fs::read_to_string(self.config()).unwrap()
    }

    fn store_file(&self) -> PathBuf {
        self.dir.path().join(xai_grok_secrets::PLAINTEXT_FILE)
    }

    fn store(&self) -> Credentials {
        if !self.store_file().exists() {
            return Credentials::default();
        }
        open_store().unwrap().load().unwrap()
    }
}

fn value_of(text: &str, server: &str, field: &str, name: &str) -> String {
    let root: toml::Value = toml::from_str(text).unwrap();
    root["mcp_servers"][server][field][name]
        .as_str()
        .unwrap()
        .to_owned()
}

fn moved(server: &str, name: &str) -> McpValueName {
    McpValueName {
        server: server.to_owned(),
        name: name.to_owned(),
    }
}

#[tokio::test]
#[serial_test::serial]
async fn literals_move_into_the_store_and_the_file_keeps_its_comments_and_other_values() {
    let home = Home::new();
    home.write(CONFIG);

    let migration = migrate_mcp_secrets_at(&home.config()).await.unwrap();

    assert_eq!(
        vec![
            moved("github", "GITHUB_TOKEN"),
            moved("linear", "X-Api-Key")
        ],
        migration.moved
    );
    assert!(migration.skipped.is_empty(), "{:?}", migration.skipped);
    let text = home.text();
    assert!(!text.contains(TOKEN) && !text.contains(API_KEY), "{text}");
    for kept in [
        "# my servers",
        "# the token",
        "# inline comment",
        "HOME_DIR = \"${HOME}\"",
        "EMPTY = \"\"",
        "Authorization = \"Bearer $LINEAR_TOKEN\"",
        "enabled = false",
    ] {
        assert!(text.contains(kept), "{kept} kept in:\n{text}");
    }

    let store = home.store();
    let configs = parse_mcp_servers_from_toml(&toml::from_str(CONFIG).unwrap());
    for (server, field, name, secret, kind) in [
        ("github", "env", "GITHUB_TOKEN", TOKEN, SecretRefKind::Env),
        (
            "linear",
            "headers",
            "X-Api-Key",
            API_KEY,
            SecretRefKind::Header,
        ),
    ] {
        let secret_ref = SecretRef::parse(&value_of(&text, server, field, name)).expect("a ref");
        assert_eq!(
            (server, kind, name),
            (secret_ref.server(), secret_ref.kind(), secret_ref.name())
        );
        let stored = &store.values[&secret_ref.id()];
        assert_eq!(secret, stored.value.as_str());
        let dest = configs[server].secret_dest(server).unwrap();
        assert!(store.value_is_bound(
            &secret_ref,
            ValueBinding {
                origin: "user",
                server,
                dest: &dest,
            }
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(home.config())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(0o600, mode & 0o777);
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_second_run_moves_nothing_and_writes_nothing() {
    let home = Home::new();
    home.write(CONFIG);
    migrate_mcp_secrets_at(&home.config()).await.unwrap();
    let text = home.text();
    let store = std::fs::read(home.store_file()).unwrap();

    let again = migrate_mcp_secrets_at(&home.config()).await.unwrap();

    assert_eq!(McpSecretsMigration::default(), again);
    assert_eq!(text, home.text());
    assert_eq!(store, std::fs::read(home.store_file()).unwrap());
}

#[tokio::test]
#[serial_test::serial]
async fn a_file_without_literals_never_opens_the_store() {
    let home = Home::new();
    home.write(
        "[mcp_servers.a]\ncommand = \"x\"\nenv = { HOME_DIR = \"${HOME}\" }\n\n[other]\nk = 1\n",
    );
    let text = home.text();

    let migration = migrate_mcp_secrets_at(&home.config()).await.unwrap();

    assert_eq!(McpSecretsMigration::default(), migration);
    assert_eq!(text, home.text());
    assert!(!home.dir.path().join(xai_grok_secrets::LOCK_FILE).exists());
    assert!(!home.store_file().exists());
}

#[test]
#[serial_test::serial]
fn the_config_is_written_only_after_the_store_holds_every_value() {
    let home = Home::new();
    let path = home.config();
    let seen_at_publish = Cell::new(None);

    migrate_text(&path, CONFIG, &open_store, |text| {
        let store = open_store().unwrap().load().unwrap();
        let held: Vec<String> = store.values.values().map(|v| v.value.to_string()).collect();
        seen_at_publish.set(Some((held, text.contains(TOKEN))));
        std::fs::write(&path, text)
    })
    .unwrap();

    let (mut held, literal_in_new_text) = seen_at_publish.take().expect("published");
    held.sort();
    let mut expected = vec![TOKEN.to_owned(), API_KEY.to_owned()];
    expected.sort();
    assert_eq!(expected, held);
    assert!(!literal_in_new_text);
}

#[test]
#[serial_test::serial]
fn a_failed_config_write_takes_the_values_out_of_the_store_again() {
    let home = Home::new();
    home.write(CONFIG);

    let err = migrate_text(&home.config(), CONFIG, &open_store, |_| {
        Err(std::io::Error::other("disk full"))
    })
    .unwrap_err();

    assert!(err.to_string().contains("disk full"), "{err}");
    assert!(!err.to_string().contains(TOKEN), "{err}");
    assert!(home.store().values.is_empty());
    assert_eq!(CONFIG, home.text());
}

#[test]
#[serial_test::serial]
fn a_store_that_cannot_be_written_leaves_the_file_as_it_is() {
    let home = Home::new();
    home.write(CONFIG);
    let published = Cell::new(false);
    let unavailable = || -> Result<CredentialStore, McpCredentialError> {
        Err(McpCredentialError::Store(SecretsError::Locked))
    };

    let err = migrate_text(&home.config(), CONFIG, &unavailable, |_| {
        published.set(true);
        Ok(())
    })
    .unwrap_err();

    assert_eq!("credentials_locked", err.code());
    assert!(!published.get());
    assert_eq!(CONFIG, home.text());
}

#[tokio::test]
#[serial_test::serial]
async fn values_that_cannot_be_bound_stay_in_the_file_and_are_reported() {
    let home = Home::new();
    let config = r#"[mcp_servers.setup-server]
command = "npx"
env = { KEY = "setup-literal" }
[mcp_servers.setup-server.setup]
fields = []

[mcp_servers.stdio-with-headers]
command = "npx"
headers = { X-Key = "never-sent" }

[mcp_servers."dotted.name"]
command = "npx"
env = { KEY = "bad-name" }

[mcp_servers.broken]
env = { KEY = "no-command" }

[mcp_servers.relative]
command = "./server"
env = { KEY = "cwd-dependent" }
"#;
    home.write(config);

    let migration = migrate_mcp_secrets_at(&home.config()).await.unwrap();

    assert!(migration.moved.is_empty(), "{:?}", migration.moved);
    let mut skipped = migration.skipped;
    skipped.sort_by(|a, b| a.0.server.cmp(&b.0.server));
    assert_eq!(
        vec![
            (moved("broken", "KEY"), McpMigrateSkip::UnreadableDefinition),
            (moved("dotted.name", "KEY"), McpMigrateSkip::InvalidName),
            (moved("relative", "KEY"), McpMigrateSkip::NoDestination),
            (moved("setup-server", "KEY"), McpMigrateSkip::NeedsSetup),
            (
                moved("stdio-with-headers", "X-Key"),
                McpMigrateSkip::UnusedField
            ),
        ],
        skipped
    );
    assert_eq!(config, home.text());
    assert!(!home.store_file().exists());
}

/// Moving a `${VAR:-text}` value into the store would end its expansion, so it stays in the file.
#[tokio::test]
#[serial_test::serial]
async fn a_value_with_a_fallback_stays_in_the_file_and_is_reported() {
    let home = Home::new();
    let config = r#"[mcp_servers.api]
url = "https://mcp.example.com/mcp"
headers = { Authorization = "Bearer ${API_TOKEN:-sk-fallback-SENTINEL}", X-Mode = "${MODE:-}" }
"#;
    home.write(config);

    let migration = migrate_mcp_secrets_at(&home.config()).await.unwrap();

    assert!(migration.moved.is_empty(), "{:?}", migration.moved);
    assert_eq!(
        vec![(moved("api", "Authorization"), McpMigrateSkip::EnvFallback)],
        migration.skipped
    );
    assert_eq!(config, home.text());
    assert!(!home.store_file().exists());
}

/// The single `${VAR}` pass of a server build is what the file meant: a `$` that names an unset
/// variable is part of the value, and `$$` is one `$`.
#[tokio::test]
#[serial_test::serial]
async fn a_value_with_a_bare_dollar_is_moved() {
    let home = Home::new();
    let _unset = xai_grok_test_support::EnvGuard::unset("MLX_AGENT_TEST_UNSET_WORD");
    home.write(
        "[mcp_servers.gh]\ncommand = \"npx\"\nenv = { PASSWORD = \"p@ss$MLX_AGENT_TEST_UNSET_WORD\" }\n",
    );

    let migration = migrate_mcp_secrets_at(&home.config()).await.unwrap();

    assert_eq!(vec![moved("gh", "PASSWORD")], migration.moved);
    let secret_ref = SecretRef::parse(&value_of(&home.text(), "gh", "env", "PASSWORD")).unwrap();
    assert_eq!(
        "p@ss$MLX_AGENT_TEST_UNSET_WORD",
        home.store().values[&secret_ref.id()].value.as_str()
    );
}

#[tokio::test]
#[serial_test::serial]
async fn an_escaped_dollar_is_moved_as_one_dollar() {
    let home = Home::new();
    home.write("[mcp_servers.gh]\ncommand = \"npx\"\nenv = { PASSWORD = \"a$$b\" }\n");

    let migration = migrate_mcp_secrets_at(&home.config()).await.unwrap();

    assert_eq!(vec![moved("gh", "PASSWORD")], migration.moved);
    let secret_ref = SecretRef::parse(&value_of(&home.text(), "gh", "env", "PASSWORD")).unwrap();
    assert_eq!("a$b", home.store().values[&secret_ref.id()].value.as_str());
}

/// With the variable set, the server gets its value in the text; a stored value would not.
#[tokio::test]
#[serial_test::serial]
async fn a_value_naming_a_set_variable_stays_and_is_reported() {
    let home = Home::new();
    let _set = xai_grok_test_support::EnvGuard::set("MLX_AGENT_TEST_SET_WORD", "1");
    let config = format!(
        "[mcp_servers.gh]\ncommand = \"npx\"\nenv = {{ PASSWORD = \"{TOKEN}$MLX_AGENT_TEST_SET_WORD\" }}\n"
    );
    home.write(&config);

    let migration = migrate_mcp_secrets_at(&home.config()).await.unwrap();

    assert!(migration.moved.is_empty(), "{:?}", migration.moved);
    assert_eq!(
        vec![(moved("gh", "PASSWORD"), McpMigrateSkip::NamesSetVariable)],
        migration.skipped
    );
    assert_eq!(config, home.text());
    assert!(!home.store_file().exists());
}

#[tokio::test]
#[serial_test::serial]
async fn a_project_file_binds_its_values_to_the_project() {
    let home = Home::new();
    let project = tempfile::tempdir().unwrap();
    let folder = project.path().join(xai_dirs::AGENT_DIR_NAME);
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("config.toml");
    std::fs::write(
        &path,
        format!("[mcp_servers.gh]\ncommand = \"npx\"\nenv = {{ TOKEN = \"{TOKEN}\" }}\n"),
    )
    .unwrap();

    let migration = migrate_mcp_secrets_at(&path).await.unwrap();

    assert_eq!(vec![moved("gh", "TOKEN")], migration.moved);
    let text = std::fs::read_to_string(&path).unwrap();
    let secret_ref = SecretRef::parse(&value_of(&text, "gh", "env", "TOKEN")).unwrap();
    let stored = &home.store().values[&secret_ref.id()];
    let root = dunce::canonicalize(project.path()).unwrap();
    assert_eq!(format!("project:{}", root.display()), stored.origin);
}

#[tokio::test]
#[serial_test::serial]
async fn an_unparseable_file_is_refused_and_left_alone() {
    let home = Home::new();
    let broken = format!("[mcp_servers.gh]\nenv = {{ T = \"{TOKEN} }}\n");
    home.write(&broken);

    let err = migrate_mcp_secrets_at(&home.config()).await.unwrap_err();

    assert!(err.to_string().contains("unparseable"), "{err}");
    assert!(err.to_string().contains("line 2, column"), "{err}");
    assert!(!err.to_string().contains(TOKEN), "{err}");
    assert_eq!(broken, home.text());
    assert!(!home.store_file().exists());
}
