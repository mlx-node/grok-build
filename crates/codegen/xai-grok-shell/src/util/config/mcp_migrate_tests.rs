use std::cell::Cell;
use std::path::PathBuf;

use super::*;
use crate::mcp_doctor::TargetPlace;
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
        place: RefPlace::Value(name.to_owned()),
    }
}

#[tokio::test]
#[serial_test::serial]
async fn literals_move_into_the_store_and_the_file_keeps_its_comments_and_other_values() {
    let home = Home::new();
    home.write(CONFIG);

    let migration = migrate_mcp_secrets_at(&home.config(), &[]).await.unwrap();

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
    migrate_mcp_secrets_at(&home.config(), &[]).await.unwrap();
    let text = home.text();
    let store = std::fs::read(home.store_file()).unwrap();

    let again = migrate_mcp_secrets_at(&home.config(), &[]).await.unwrap();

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

    let migration = migrate_mcp_secrets_at(&home.config(), &[]).await.unwrap();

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

    migrate_text(&path, CONFIG, &[], &open_store, |text| {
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

    let err = migrate_text(&home.config(), CONFIG, &[], &open_store, |_| {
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

    let err = migrate_text(&home.config(), CONFIG, &[], &unavailable, |_| {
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

    let migration = migrate_mcp_secrets_at(&home.config(), &[]).await.unwrap();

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

    let migration = migrate_mcp_secrets_at(&home.config(), &[]).await.unwrap();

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

    let migration = migrate_mcp_secrets_at(&home.config(), &[]).await.unwrap();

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

    let migration = migrate_mcp_secrets_at(&home.config(), &[]).await.unwrap();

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

    let migration = migrate_mcp_secrets_at(&home.config(), &[]).await.unwrap();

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

    let migration = migrate_mcp_secrets_at(&path, &[]).await.unwrap();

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

    let err = migrate_mcp_secrets_at(&home.config(), &[])
        .await
        .unwrap_err();

    assert!(err.to_string().contains("unparseable"), "{err}");
    assert!(err.to_string().contains("line 2, column"), "{err}");
    assert!(!err.to_string().contains(TOKEN), "{err}");
    assert_eq!(broken, home.text());
    assert!(!home.store_file().exists());
}

const DSN: &str = "postgres://app:pg_migrate_SENTINEL_5d1e@db.internal/app";

fn selected(server: &str, place: RefPlace) -> McpValueName {
    McpValueName {
        server: server.to_owned(),
        place,
    }
}

fn dest_of(text: &str, server: &str) -> String {
    let configs = parse_mcp_servers_from_toml(&toml::from_str(text).unwrap());
    configs[server].secret_dest(server).unwrap()
}

fn arg_ref(text: &str, server: &str, position: usize) -> SecretRef {
    let root: toml::Value = toml::from_str(text).unwrap();
    SecretRef::parse(
        root["mcp_servers"][server]["args"][position - 1]
            .as_str()
            .unwrap(),
    )
    .expect("an arg ref")
}

fn is_bound(store: &Credentials, secret_ref: &SecretRef, server: &str, dest: &str) -> bool {
    store.value_is_bound(
        secret_ref,
        ValueBinding {
            origin: "user",
            server,
            dest,
        },
    )
}

/// A stdio destination hashes the args as written, so moving one changes it: the refs the
/// server already holds move to the new destination with it.
#[tokio::test]
#[serial_test::serial]
async fn a_named_argument_moves_and_the_servers_env_refs_are_rebound() {
    let home = Home::new();
    home.write(&format!(
        "[mcp_servers.pg]\ncommand = \"npx\"\n\
         args = [\"-y\", \"server-postgres\", \"{DSN}\"] # the database\n\
         env = {{ TOKEN = \"{TOKEN}\" }}\n"
    ));
    migrate_mcp_secrets_at(&home.config(), &[]).await.unwrap();
    let before = home.text();
    let token_ref = SecretRef::parse(&value_of(&before, "pg", "env", "TOKEN")).unwrap();
    assert!(is_bound(
        &home.store(),
        &token_ref,
        "pg",
        &dest_of(&before, "pg")
    ));

    let migration = migrate_mcp_secrets_at(&home.config(), &[selected("pg", RefPlace::Arg(3))])
        .await
        .unwrap();

    assert_eq!(vec![selected("pg", RefPlace::Arg(3))], migration.moved);
    assert!(migration.skipped.is_empty(), "{:?}", migration.skipped);
    let after = home.text();
    assert!(!after.contains(DSN), "{after}");
    assert!(after.contains("# the database"), "{after}");
    let dsn_ref = arg_ref(&after, "pg", 3);
    assert_eq!((SecretRefKind::Arg, "3"), (dsn_ref.kind(), dsn_ref.name()));
    let new_dest = dest_of(&after, "pg");
    assert_ne!(dest_of(&before, "pg"), new_dest);
    let store = home.store();
    assert_eq!(DSN, store.values[&dsn_ref.id()].value.as_str());
    assert!(is_bound(&store, &dsn_ref, "pg", &new_dest));
    assert!(is_bound(&store, &token_ref, "pg", &new_dest));
}

/// A query value is stored as the server gets it, decoded, and the rest of the URL keeps its bytes.
#[tokio::test]
#[serial_test::serial]
async fn a_named_query_value_moves_decoded() {
    let home = Home::new();
    home.write(
        "[mcp_servers.api]\n\
         url = \"https://mcp.example.test/mcp?team=a%20b&api_key=lin_api_migrate%5FSENTINEL_2b9c&x\"\n",
    );

    let migration = migrate_mcp_secrets_at(
        &home.config(),
        &[selected("api", RefPlace::Query("api_key".to_owned()))],
    )
    .await
    .unwrap();

    assert_eq!(
        vec![selected("api", RefPlace::Query("api_key".to_owned()))],
        migration.moved
    );
    let text = home.text();
    let root: toml::Value = toml::from_str(&text).unwrap();
    let url = root["mcp_servers"]["api"]["url"].as_str().unwrap();
    let (head, rest) = url.split_once("api_key=").unwrap();
    let (written, tail) = rest.split_once('&').unwrap();
    assert_eq!(
        ("https://mcp.example.test/mcp?team=a%20b&", "x"),
        (head, tail)
    );
    let secret_ref = SecretRef::parse(written).expect("a query ref");
    assert_eq!(
        (SecretRefKind::Query, "api_key"),
        (secret_ref.kind(), secret_ref.name())
    );
    let store = home.store();
    assert_eq!(API_KEY, store.values[&secret_ref.id()].value.as_str());
    assert!(is_bound(&store, &secret_ref, "api", &dest_of(&text, "api")));
}

/// Without a selection nothing in args or URLs moves; what looks like a secret is reported with
/// the place a selection names.
#[tokio::test]
#[serial_test::serial]
async fn a_flagged_argument_not_named_is_reported_with_its_flag() {
    let home = Home::new();
    let config = format!(
        "[mcp_servers.pg]\ncommand = \"npx\"\nargs = [\"--token\", \"{TOKEN}\"]\n\n\
         [mcp_servers.api]\nurl = \"https://user:{API_KEY}@mcp.example.test/mcp\"\n"
    );
    home.write(&config);

    let migration = migrate_mcp_secrets_at(&home.config(), &[]).await.unwrap();

    assert_eq!(
        McpSecretsMigration {
            moved: Vec::new(),
            skipped: Vec::new(),
            flagged: vec![
                (
                    "pg".to_owned(),
                    TargetFinding {
                        place: TargetPlace::Arg(2),
                        what: "the value of --token".to_owned(),
                    }
                ),
                (
                    "api".to_owned(),
                    TargetFinding {
                        place: TargetPlace::Password,
                        what: "password".to_owned(),
                    }
                ),
            ],
        },
        migration
    );
    assert_eq!(config, home.text());
    assert!(!home.store_file().exists());
}

#[tokio::test]
#[serial_test::serial]
async fn a_named_argument_that_is_not_a_literal_is_skipped() {
    let home = Home::new();
    let config = "[mcp_servers.pg]\ncommand = \"npx\"\n\
                  args = [\"${DB_URL}\", \"secret:mcp.pg.arg.2.0a1b2c3d\", \"\"]\n\n\
                  [mcp_servers.api]\nurl = \"https://h.test/mcp?k=${K}&k=2&bad=%ff&bare\"\n";
    home.write(config);
    let query = |name: &str| RefPlace::Query(name.to_owned());
    let selections = [
        selected("pg", RefPlace::Arg(1)),
        selected("pg", RefPlace::Arg(2)),
        selected("pg", RefPlace::Arg(3)),
        selected("pg", RefPlace::Arg(4)),
        selected("pg", RefPlace::Arg(0)),
        selected("pg", query("k")),
        selected("api", RefPlace::Arg(1)),
        selected("api", query("k")),
        selected("api", query("bad")),
        selected("api", query("bare")),
        selected("api", query("missing")),
    ];

    let migration = migrate_mcp_secrets_at(&home.config(), &selections)
        .await
        .unwrap();

    assert!(migration.moved.is_empty(), "{:?}", migration.moved);
    assert_eq!(
        vec![
            (
                selected("api", RefPlace::Arg(1)),
                McpMigrateSkip::WrongTransport
            ),
            (selected("api", query("k")), McpMigrateSkip::NoSuchPlace),
            (selected("api", query("bad")), McpMigrateSkip::NotALiteral),
            (selected("api", query("bare")), McpMigrateSkip::NotALiteral),
            (
                selected("api", query("missing")),
                McpMigrateSkip::NoSuchPlace
            ),
            (
                selected("pg", RefPlace::Arg(1)),
                McpMigrateSkip::NotALiteral
            ),
            (
                selected("pg", RefPlace::Arg(2)),
                McpMigrateSkip::NotALiteral
            ),
            (
                selected("pg", RefPlace::Arg(3)),
                McpMigrateSkip::NotALiteral
            ),
            (
                selected("pg", RefPlace::Arg(4)),
                McpMigrateSkip::NoSuchPlace
            ),
            (
                selected("pg", RefPlace::Arg(0)),
                McpMigrateSkip::NoSuchPlace
            ),
            (selected("pg", query("k")), McpMigrateSkip::WrongTransport),
        ],
        {
            let mut skipped = migration.skipped;
            skipped.sort_by(|a, b| a.0.server.cmp(&b.0.server));
            skipped
        }
    );
    assert!(migration.flagged.is_empty(), "{:?}", migration.flagged);
    assert_eq!(config, home.text());
    assert!(!home.store_file().exists());
}

/// A named argument stays, and is reported, for the same reasons an env or header value does (a
/// missing destination before a server name no ref can hold); a run that names places flags
/// nothing else.
#[tokio::test]
#[serial_test::serial]
async fn a_named_argument_that_cannot_be_bound_stays_and_is_reported() {
    let home = Home::new();
    let _set = xai_grok_test_support::EnvGuard::set("MLX_AGENT_TEST_SET_WORD", "1");
    let config = format!(
        "[mcp_servers.pg]\ncommand = \"npx\"\n\
         args = [\"${{DB_URL:-{DSN}}}\", \"{TOKEN}$MLX_AGENT_TEST_SET_WORD\"]\n\n\
         [mcp_servers.\"rel.ative\"]\ncommand = \"./server\"\nargs = [\"{TOKEN}\"]\n\n\
         [mcp_servers.setup-server]\ncommand = \"npx\"\nargs = [\"{TOKEN}\"]\n\
         [mcp_servers.setup-server.setup]\nfields = []\n\n\
         [mcp_servers.gh]\ncommand = \"npx\"\nargs = [\"--token\", \"{TOKEN}\"]\n"
    );
    home.write(&config);
    let selections = [
        selected("pg", RefPlace::Arg(1)),
        selected("pg", RefPlace::Arg(2)),
        selected("rel.ative", RefPlace::Arg(1)),
        selected("setup-server", RefPlace::Arg(1)),
    ];

    let migration = migrate_mcp_secrets_at(&home.config(), &selections)
        .await
        .unwrap();

    assert!(migration.moved.is_empty(), "{:?}", migration.moved);
    assert_eq!(
        vec![
            (
                selected("pg", RefPlace::Arg(1)),
                McpMigrateSkip::EnvFallback
            ),
            (
                selected("pg", RefPlace::Arg(2)),
                McpMigrateSkip::NamesSetVariable
            ),
            (
                selected("rel.ative", RefPlace::Arg(1)),
                McpMigrateSkip::NoDestination
            ),
            (
                selected("setup-server", RefPlace::Arg(1)),
                McpMigrateSkip::NeedsSetup
            ),
        ],
        {
            let mut skipped = migration.skipped;
            skipped.sort_by(|a, b| a.0.server.cmp(&b.0.server));
            skipped
        }
    );
    assert!(migration.flagged.is_empty(), "{:?}", migration.flagged);
    assert_eq!(config, home.text());
    assert!(!home.store_file().exists());
}

#[tokio::test]
#[serial_test::serial]
async fn a_place_named_twice_moves_once() {
    let home = Home::new();
    home.write(&format!(
        "[mcp_servers.pg]\ncommand = \"npx\"\nargs = [\"{DSN}\"]\n"
    ));

    let migration = migrate_mcp_secrets_at(
        &home.config(),
        &[
            selected("pg", RefPlace::Arg(1)),
            selected("pg", RefPlace::Arg(1)),
        ],
    )
    .await
    .unwrap();

    assert_eq!(vec![selected("pg", RefPlace::Arg(1))], migration.moved);
    let store = home.store();
    assert_eq!(1, store.values.len());
    let dsn_ref = arg_ref(&home.text(), "pg", 1);
    assert_eq!(DSN, store.values[&dsn_ref.id()].value.as_str());
}

#[test]
#[serial_test::serial]
fn a_failed_publish_rebinds_back() {
    let home = Home::new();
    home.write(&format!(
        "[mcp_servers.pg]\ncommand = \"npx\"\nargs = [\"{DSN}\"]\nenv = {{ TOKEN = \"{TOKEN}\" }}\n"
    ));
    migrate_text(&home.config(), &home.text(), &[], &open_store, |text| {
        std::fs::write(home.config(), text)
    })
    .unwrap();
    let before = home.text();
    let token_ref = SecretRef::parse(&value_of(&before, "pg", "env", "TOKEN")).unwrap();
    let rebound_at_publish = Cell::new(false);

    let err = migrate_text(
        &home.config(),
        &before,
        &[selected("pg", RefPlace::Arg(1))],
        &open_store,
        |text| {
            let store = open_store().unwrap().load().unwrap();
            rebound_at_publish.set(is_bound(&store, &token_ref, "pg", &dest_of(text, "pg")));
            Err(std::io::Error::other("disk full"))
        },
    )
    .unwrap_err();

    assert!(err.to_string().contains("disk full"), "{err}");
    assert!(
        rebound_at_publish.get(),
        "bound to the new destination before publish"
    );
    let store = home.store();
    assert_eq!(
        1,
        store.values.len(),
        "the moved argument is taken out again"
    );
    assert!(is_bound(&store, &token_ref, "pg", &dest_of(&before, "pg")));
    assert_eq!(before, home.text());
}
