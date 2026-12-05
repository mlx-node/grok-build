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
