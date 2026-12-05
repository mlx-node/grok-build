use std::path::PathBuf;

use super::*;
use crate::util::config::delete_mcp_server_config_at;
use xai_grok_secrets::Credentials;

const SENTINEL: &str = "sk-sentinel-4b1d";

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

    fn config_text(&self) -> String {
        std::fs::read_to_string(self.config()).unwrap()
    }

    fn entry(&self, name: &str) -> TomlValue {
        let root: TomlValue = toml::from_str(&self.config_text()).unwrap();
        root.get("mcp_servers")
            .and_then(|s| s.get(name))
            .cloned()
            .unwrap_or_else(|| panic!("no entry {name}"))
    }

    fn store(&self) -> Credentials {
        if !self
            .dir
            .path()
            .join(xai_grok_secrets::PLAINTEXT_FILE)
            .exists()
        {
            return Credentials::default();
        }
        xai_grok_secrets::open_default().unwrap().load().unwrap()
    }
}

fn stdio(args: &[&str]) -> McpServerConfig {
    McpServerConfig {
        transport: McpServerTransportConfig::Stdio {
            command: "npx".to_owned(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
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
    }
}

fn http(url: &str) -> McpServerConfig {
    McpServerConfig {
        transport: McpServerTransportConfig::StreamableHttp {
            url: url.to_owned(),
            transport_type: None,
            bearer_token_env_var: None,
            bearer_token_file: None,
            headers: None,
            oauth_client_id: None,
            oauth_client_secret_env_var: None,
            oauth_scopes: None,
        },
        ..stdio(&[])
    }
}

fn upsert(config: McpServerConfig, values: Vec<(&str, McpValueEdit)>) -> McpServerUpsert {
    McpServerUpsert {
        config,
        values: values
            .into_iter()
            .map(|(key, edit)| (key.to_owned(), edit))
            .collect(),
        target_secrets: Vec::new(),
    }
}

fn with_targets(config: McpServerConfig, targets: Vec<(RefPlace, &str)>) -> McpServerUpsert {
    McpServerUpsert {
        target_secrets: targets
            .into_iter()
            .map(|(place, value)| (place, Zeroizing::new(value.to_owned())))
            .collect(),
        ..upsert(config, Vec::new())
    }
}

fn set(value: &str) -> McpValueEdit {
    McpValueEdit::Set(Zeroizing::new(value.to_owned()))
}

fn env_value(entry: &TomlValue, key: &str) -> String {
    entry
        .get("env")
        .and_then(|e| e.get(key))
        .and_then(TomlValue::as_str)
        .unwrap_or_else(|| panic!("no env {key}"))
        .to_owned()
}

#[tokio::test]
#[serial_test::serial]
async fn a_set_value_goes_to_the_store_and_config_gets_a_bound_ref() {
    let home = Home::new();
    let config = stdio(&["-y", "srv"]);
    let dest = config.secret_dest("gh").unwrap();
    upsert_mcp_server_at(
        &home.config(),
        "gh",
        upsert(
            config,
            vec![
                ("TOKEN", set(SENTINEL)),
                ("MODE", McpValueEdit::SetPlain("fast".into())),
            ],
        ),
    )
    .await
    .unwrap();

    assert!(
        !home.config_text().contains(SENTINEL),
        "{}",
        home.config_text()
    );
    let entry = home.entry("gh");
    assert_eq!("fast", env_value(&entry, "MODE"));
    let secret_ref = SecretRef::parse(&env_value(&entry, "TOKEN")).expect("a ref");
    assert_eq!(
        ("gh", SecretRefKind::Env, "TOKEN"),
        (secret_ref.server(), secret_ref.kind(), secret_ref.name())
    );
    let store = home.store();
    let stored = store.values.get(&secret_ref.id()).expect("stored");
    assert_eq!(SENTINEL, stored.value.as_str());
    assert_eq!(
        ("user", "gh", dest.as_str()),
        (
            stored.origin.as_str(),
            stored.server.as_str(),
            stored.dest.as_str()
        )
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(home.config())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(0o600, mode);
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_definition_without_refs_never_opens_the_store() {
    let home = Home::new();
    upsert_mcp_server_at(
        &home.config(),
        "plain",
        upsert(stdio(&[]), vec![("A", McpValueEdit::SetPlain("1".into()))]),
    )
    .await
    .unwrap();
    assert_eq!("1", env_value(&home.entry("plain"), "A"));
    assert!(
        !home
            .dir
            .path()
            .join(xai_grok_secrets::PLAINTEXT_FILE)
            .exists()
    );
    assert!(!home.dir.path().join(xai_grok_secrets::LOCK_FILE).exists());
}

#[tokio::test]
#[serial_test::serial]
async fn keep_holds_a_ref_while_the_destination_stays_and_refuses_a_new_one() {
    let home = Home::new();
    let path = home.config();
    upsert_mcp_server_at(
        &path,
        "gh",
        upsert(stdio(&["a"]), vec![("TOKEN", set(SENTINEL))]),
    )
    .await
    .unwrap();
    let first = env_value(&home.entry("gh"), "TOKEN");

    upsert_mcp_server_at(
        &path,
        "gh",
        upsert(
            stdio(&["a"]),
            vec![
                ("TOKEN", McpValueEdit::Keep),
                ("EXTRA", McpValueEdit::SetPlain("x".into())),
            ],
        ),
    )
    .await
    .unwrap();
    assert_eq!(first, env_value(&home.entry("gh"), "TOKEN"));
    assert_eq!(1, home.store().values.len());

    let before = home.config_text();
    let err = upsert_mcp_server_at(
        &path,
        "gh",
        upsert(stdio(&["b"]), vec![("TOKEN", McpValueEdit::Keep)]),
    )
    .await
    .unwrap_err();
    assert_eq!("secret_rebind_required", err.code(), "{err}");
    assert!(err.to_string().contains("TOKEN"), "{err}");
    assert_eq!(before, home.config_text(), "a refused keep writes nothing");
    assert_eq!(1, home.store().values.len());
}

#[tokio::test]
#[serial_test::serial]
async fn keep_of_a_name_the_saved_server_lacks_is_refused() {
    let home = Home::new();
    let err = upsert_mcp_server_at(
        &home.config(),
        "gh",
        upsert(stdio(&[]), vec![("TOKEN", McpValueEdit::Keep)]),
    )
    .await
    .unwrap_err();
    assert_eq!("invalid_secret_field", err.code());
    assert!(matches!(err, McpUpsertError::KeepMissing { ref key } if key == "TOKEN"));
    assert!(!home.config().exists());
}

#[tokio::test]
#[serial_test::serial]
async fn a_replaced_value_leaves_the_store_once_no_entry_refers_to_it() {
    let home = Home::new();
    let path = home.config();
    upsert_mcp_server_at(&path, "gh", upsert(stdio(&[]), vec![("TOKEN", set("old"))]))
        .await
        .unwrap();
    let old = SecretRef::parse(&env_value(&home.entry("gh"), "TOKEN")).unwrap();

    upsert_mcp_server_at(&path, "gh", upsert(stdio(&[]), vec![("TOKEN", set("new"))]))
        .await
        .unwrap();
    let new = SecretRef::parse(&env_value(&home.entry("gh"), "TOKEN")).unwrap();
    assert_ne!(old, new);
    let store = home.store();
    assert!(!store.values.contains_key(&old.id()), "old value dropped");
    assert_eq!("new", store.values.get(&new.id()).unwrap().value.as_str());

    upsert_mcp_server_at(
        &path,
        "gh",
        upsert(stdio(&[]), vec![("TOKEN", McpValueEdit::Delete)]),
    )
    .await
    .unwrap();
    assert!(home.entry("gh").get("env").is_none());
    assert!(
        home.store().values.is_empty(),
        "a deleted name drops its value"
    );
}

#[tokio::test]
#[serial_test::serial]
async fn a_value_another_entry_still_refers_to_stays_stored() {
    let home = Home::new();
    let path = home.config();
    upsert_mcp_server_at(&path, "gh", upsert(stdio(&[]), vec![("TOKEN", set("v"))]))
        .await
        .unwrap();
    let shared = env_value(&home.entry("gh"), "TOKEN");
    let text = home.config_text();
    std::fs::write(
        &path,
        format!(
            "{text}\n[mcp_servers.copy]\ncommand = \"npx\"\nenv = {{ TOKEN = \"{shared}\" }}\n"
        ),
    )
    .unwrap();

    upsert_mcp_server_at(
        &path,
        "gh",
        upsert(
            stdio(&[]),
            vec![("TOKEN", McpValueEdit::SetPlain("lit".into()))],
        ),
    )
    .await
    .unwrap();
    let id = SecretRef::parse(&shared).unwrap().id();
    assert!(home.store().values.contains_key(&id), "copy still uses it");
}

/// Two project config files; `gh` in the first holds a stored `TOKEN`, and its ref text is
/// copied into the second, as when a project's agent folder is copied into a new worktree.
/// Returns the store id of the first project's value and the second file.
async fn ref_copied_into_another_project(
    first: &tempfile::TempDir,
    second: &tempfile::TempDir,
) -> (String, PathBuf) {
    let first = first.path().join(".mlx-agent").join("config.toml");
    let second = second.path().join(".mlx-agent").join("config.toml");
    for path in [&first, &second] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    upsert_mcp_server_at(
        &first,
        "gh",
        upsert(stdio(&[]), vec![("TOKEN", set(SENTINEL))]),
    )
    .await
    .unwrap();
    let root: TomlValue = toml::from_str(&std::fs::read_to_string(&first).unwrap()).unwrap();
    let copied = env_value(root.get("mcp_servers").unwrap().get("gh").unwrap(), "TOKEN");
    std::fs::write(
        &second,
        format!("[mcp_servers.gh]\ncommand = \"npx\"\nenv = {{ TOKEN = \"{copied}\" }}\n"),
    )
    .unwrap();
    (SecretRef::parse(&copied).unwrap().id(), second)
}

#[tokio::test]
#[serial_test::serial]
async fn replacing_a_ref_copied_from_another_project_keeps_that_projects_value() {
    let home = Home::new();
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (id, copy) = ref_copied_into_another_project(&first, &second).await;

    upsert_mcp_server_at(
        &copy,
        "gh",
        upsert(stdio(&[]), vec![("TOKEN", set("other"))]),
    )
    .await
    .unwrap();
    let store = home.store();
    assert_eq!(
        SENTINEL,
        store.values.get(&id).expect("kept").value.as_str()
    );
    assert_eq!(2, store.values.len(), "the copy's new value is stored too");
}

#[tokio::test]
#[serial_test::serial]
async fn deleting_a_ref_copied_from_another_project_keeps_that_projects_value() {
    let home = Home::new();
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (id, copy) = ref_copied_into_another_project(&first, &second).await;

    delete_mcp_server_config_at(&copy, "gh", second.path(), None)
        .await
        .unwrap();
    assert!(!std::fs::read_to_string(&copy).unwrap().contains("gh"));
    let store = home.store();
    assert_eq!(
        SENTINEL,
        store.values.get(&id).expect("kept").value.as_str()
    );
}

#[tokio::test]
#[serial_test::serial]
async fn a_header_name_a_ref_cannot_hold_is_refused_before_any_write() {
    let home = Home::new();
    let err = upsert_mcp_server_at(
        &home.config(),
        "api",
        upsert(
            http("https://mcp.example.com/mcp"),
            vec![("X.Api.Key", set(SENTINEL))],
        ),
    )
    .await
    .unwrap_err();
    assert_eq!("invalid_secret_field", err.code());
    assert!(!err.to_string().contains(SENTINEL));
    assert!(!format!("{err:?}").contains(SENTINEL));
    assert!(!home.config().exists());
    assert!(home.store().values.is_empty());
}

#[tokio::test]
#[serial_test::serial]
async fn a_header_secret_is_bound_to_the_url_host() {
    let home = Home::new();
    upsert_mcp_server_at(
        &home.config(),
        "api",
        upsert(
            http("https://mcp.example.com/mcp"),
            vec![("X-Api-Key", set(SENTINEL))],
        ),
    )
    .await
    .unwrap();
    let entry = home.entry("api");
    let header = entry
        .get("headers")
        .and_then(|h| h.get("X-Api-Key"))
        .and_then(TomlValue::as_str)
        .unwrap();
    let secret_ref = SecretRef::parse(header).unwrap();
    assert_eq!(SecretRefKind::Header, secret_ref.kind());
    let store = home.store();
    assert_eq!(
        "url:https://mcp.example.com:443",
        store.values.get(&secret_ref.id()).unwrap().dest
    );
}

#[tokio::test]
#[serial_test::serial]
async fn a_project_value_is_bound_to_the_project_root() {
    let home = Home::new();
    let project = tempfile::tempdir().unwrap();
    let path = project.path().join(".mlx-agent").join("config.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    upsert_mcp_server_at(&path, "gh", upsert(stdio(&[]), vec![("TOKEN", set("p"))]))
        .await
        .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let root: TomlValue = toml::from_str(&text).unwrap();
    let entry = root
        .get("mcp_servers")
        .and_then(|servers| servers.get("gh"))
        .unwrap();
    let value = env_value(entry, "TOKEN");
    let stored = home
        .store()
        .values
        .remove(&SecretRef::parse(&value).unwrap().id())
        .unwrap();
    let canonical = dunce::canonicalize(project.path()).unwrap();
    assert_eq!(format!("project:{}", canonical.display()), stored.origin);
}

#[tokio::test]
#[serial_test::serial]
async fn deleting_a_server_drops_its_stored_values() {
    let home = Home::new();
    let path = home.config();
    upsert_mcp_server_at(&path, "gh", upsert(stdio(&[]), vec![("TOKEN", set("v"))]))
        .await
        .unwrap();
    upsert_mcp_server_at(
        &path,
        "other",
        upsert(stdio(&["o"]), vec![("TOKEN", set("w"))]),
    )
    .await
    .unwrap();
    assert_eq!(2, home.store().values.len());
    delete_mcp_server_config_at(&path, "gh", home.dir.path(), None)
        .await
        .unwrap();
    let store = home.store();
    assert_eq!(1, store.values.len());
    assert!(store.values.values().all(|v| v.server == "other"));
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn a_failed_config_write_takes_the_new_values_out_again() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = Home::new();
    let project = tempfile::tempdir().unwrap();
    let folder = project.path().join(".mlx-agent");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    struct Writable(PathBuf);
    impl Drop for Writable {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    let _restore = Writable(folder.clone());
    if std::fs::write(folder.join("probe"), "").is_ok() {
        // Running as root: the folder stays writable.
        return;
    }

    let err = upsert_mcp_server_at(
        &folder.join("config.toml"),
        "gh",
        upsert(stdio(&[]), vec![("TOKEN", set(SENTINEL))]),
    )
    .await
    .unwrap_err();
    assert!(!err.to_string().contains(SENTINEL), "{err}");
    assert!(
        home.store().values.is_empty(),
        "the new value was taken out"
    );
}

#[tokio::test]
#[serial_test::serial]
async fn concurrent_upserts_keep_every_server() {
    let home = Home::new();
    let path = home.config();
    let writers = (0..6).map(|i| {
        let path = path.clone();
        async move {
            upsert_mcp_server_at(
                &path,
                &format!("s{i}"),
                upsert(stdio(&[]), vec![("TOKEN", set("v"))]),
            )
            .await
        }
    });
    for result in futures::future::join_all(writers).await {
        result.unwrap();
    }
    let root: TomlValue = toml::from_str(&home.config_text()).unwrap();
    let servers = root
        .get("mcp_servers")
        .and_then(TomlValue::as_table)
        .unwrap();
    assert_eq!(6, servers.len());
    assert_eq!(6, home.store().values.len());
}

#[test]
fn a_value_edit_debug_never_shows_the_value() {
    let shown = format!(
        "{:?}",
        upsert(
            stdio(&[]),
            vec![
                ("A", set(SENTINEL)),
                ("B", McpValueEdit::SetPlain(SENTINEL.into()))
            ]
        )
    );
    assert!(!shown.contains(SENTINEL), "{shown}");
}

/// Store `value` under `secret_ref` for `server` in the user config's origin.
fn store_user_value(secret_ref: &str, server: &str, dest: &str) {
    let secret_ref = SecretRef::parse(secret_ref).expect("a ref");
    xai_grok_secrets::open_default()
        .unwrap()
        .update(|credentials| {
            let binding = ValueBinding {
                origin: "user",
                server,
                dest,
            };
            assert!(credentials.insert_value(&secret_ref, Zeroizing::new("v".to_owned()), binding));
            Ok::<_, SecretsError>(())
        })
        .unwrap();
}

#[tokio::test]
#[serial_test::serial]
async fn deleting_a_server_drops_its_arg_and_query_values() {
    const ARG_REF: &str = "secret:mcp.pg.arg.2.0a1b2c3d";
    const QUERY_REF: &str = "secret:mcp.search.query.key.0a1b2c3e";
    const KEPT_REF: &str = "secret:mcp.kept.arg.1.0a1b2c3f";
    let home = Home::new();
    let path = home.config();
    std::fs::write(
        &path,
        format!(
            "[mcp_servers.pg]\ncommand = \"pg-mcp\"\nargs = [\"--dsn\", \"{ARG_REF}\"]\n\n\
             [mcp_servers.search]\nurlTemplate = \"https://api.example.test/mcp?key={QUERY_REF}\"\n\n\
             [mcp_servers.kept]\ncommand = \"kept-mcp\"\nargs = [\"{KEPT_REF}\"]\n"
        ),
    )
    .unwrap();
    store_user_value(ARG_REF, "pg", "cmd:x");
    store_user_value(QUERY_REF, "search", "url:https://api.example.test");
    store_user_value(KEPT_REF, "kept", "cmd:y");

    for name in ["pg", "search"] {
        delete_mcp_server_config_at(&path, name, home.dir.path(), None)
            .await
            .unwrap();
    }

    let store = home.store();
    let left: Vec<&str> = store.values.values().map(|v| v.server.as_str()).collect();
    assert_eq!(vec!["kept"], left);
}

fn args_of(entry: &TomlValue) -> Vec<String> {
    entry
        .get("args")
        .and_then(TomlValue::as_array)
        .into_iter()
        .flatten()
        .filter_map(|arg| Some(arg.as_str()?.to_owned()))
        .collect()
}

#[tokio::test]
#[serial_test::serial]
async fn an_arg_secret_is_stored_and_the_file_holds_its_ref() {
    let home = Home::new();

    let written = upsert_mcp_server_at(
        &home.config(),
        "pg",
        with_targets(
            stdio(&["--dsn", "", "--read-only"]),
            vec![(RefPlace::Arg(2), SENTINEL)],
        ),
    )
    .await
    .unwrap();

    assert!(
        !home.config_text().contains(SENTINEL),
        "{}",
        home.config_text()
    );
    let args = args_of(&home.entry("pg"));
    assert_eq!(
        ("--dsn", "--read-only"),
        (args[0].as_str(), args[2].as_str())
    );
    let secret_ref = SecretRef::parse(&args[1]).expect("a ref");
    assert_eq!(
        ("pg", SecretRefKind::Arg, "2"),
        (secret_ref.server(), secret_ref.kind(), secret_ref.name())
    );
    let store = home.store();
    let stored = store.values.get(&secret_ref.id()).expect("stored");
    assert_eq!(SENTINEL, stored.value.as_str());
    // Bound to the destination of the definition as written, ref text in place.
    assert_eq!(
        written.secret_dest("pg").expect("dest"),
        stored.dest,
        "{written:?}"
    );
    assert_ne!(
        stdio(&["--dsn", "", "--read-only"]).secret_dest("pg"),
        Some(stored.dest.clone())
    );
}

#[tokio::test]
#[serial_test::serial]
async fn a_query_secret_is_stored_and_the_url_holds_its_ref() {
    let home = Home::new();

    upsert_mcp_server_at(
        &home.config(),
        "search",
        with_targets(
            http("https://api.example.test/mcp?api_key&region=eu"),
            vec![(RefPlace::Query("api_key".to_owned()), SENTINEL)],
        ),
    )
    .await
    .unwrap();

    assert!(
        !home.config_text().contains(SENTINEL),
        "{}",
        home.config_text()
    );
    let url = home
        .entry("search")
        .get("url")
        .and_then(TomlValue::as_str)
        .expect("url")
        .to_owned();
    let (before, rest) = url.split_once("api_key=").expect("the parameter");
    let (secret_text, after) = rest.split_once('&').expect("the next parameter");
    assert_eq!(
        ("https://api.example.test/mcp?", "region=eu"),
        (before, after)
    );
    let secret_ref = SecretRef::parse(secret_text).expect("a ref");
    assert_eq!(
        ("search", SecretRefKind::Query, "api_key"),
        (secret_ref.server(), secret_ref.kind(), secret_ref.name())
    );
    let store = home.store();
    let stored = store.values.get(&secret_ref.id()).expect("stored");
    // The query is not part of the destination.
    let dest = xai_grok_config::mcp_servers::http_secret_dest("https://api.example.test/mcp")
        .expect("dest");
    assert_eq!(
        (SENTINEL, dest.as_str()),
        (stored.value.as_str(), stored.dest.as_str())
    );
}

#[tokio::test]
#[serial_test::serial]
async fn a_kept_arg_ref_after_an_args_change_needs_a_rebind() {
    let home = Home::new();
    let path = home.config();
    upsert_mcp_server_at(
        &path,
        "pg",
        with_targets(stdio(&["--dsn", ""]), vec![(RefPlace::Arg(2), SENTINEL)]),
    )
    .await
    .unwrap();
    let saved = args_of(&home.entry("pg"));
    let saved: Vec<&str> = saved.iter().map(String::as_str).collect();

    // Sent back as saved: the ref stays.
    upsert_mcp_server_at(&path, "pg", upsert(stdio(&saved), Vec::new()))
        .await
        .unwrap();
    assert_eq!(saved, args_of(&home.entry("pg")));

    let before = home.config_text();
    let mut more = saved.clone();
    more.push("--verbose");
    let err = upsert_mcp_server_at(&path, "pg", upsert(stdio(&more), Vec::new()))
        .await
        .unwrap_err();
    assert_eq!("secret_rebind_required", err.code(), "{err}");
    assert!(err.to_string().contains("argument 2"), "{err}");
    assert_eq!(
        before,
        home.config_text(),
        "a refused upsert writes nothing"
    );
    assert_eq!(1, home.store().values.len());
}

#[tokio::test]
#[serial_test::serial]
async fn a_target_at_no_such_place_is_refused_before_any_write() {
    let home = Home::new();
    let cases = [
        (stdio(&["--dsn"]), RefPlace::Arg(2)),
        (stdio(&["--dsn"]), RefPlace::Arg(0)),
        (stdio(&["--dsn"]), RefPlace::Query("key".to_owned())),
        (http("https://h.test/mcp?key=1"), RefPlace::Arg(1)),
        (
            http("https://h.test/mcp?other=1"),
            RefPlace::Query("key".to_owned()),
        ),
        (
            http("https://h.test/mcp?key=1&key=2"),
            RefPlace::Query("key".to_owned()),
        ),
        (stdio(&["--dsn"]), RefPlace::Value("TOKEN".to_owned())),
    ];
    for (config, place) in cases {
        let label = place.label();
        let err = upsert_mcp_server_at(
            &home.config(),
            "srv",
            with_targets(config, vec![(place, SENTINEL)]),
        )
        .await
        .unwrap_err();
        assert_eq!("invalid_secret_field", err.code(), "{label}: {err}");
        assert!(err.to_string().contains(&label), "{err}");
        assert!(!err.to_string().contains(SENTINEL), "{err}");
    }
    assert!(!home.config().exists());
    assert!(home.store().values.is_empty());
}

#[test]
fn an_upsert_debug_never_shows_a_target_value() {
    let text = format!(
        "{:?}",
        with_targets(stdio(&["--dsn", ""]), vec![(RefPlace::Arg(2), SENTINEL)])
    );

    assert!(!text.contains(SENTINEL), "{text}");
    assert!(text.contains("argument 2"), "{text}");
}
