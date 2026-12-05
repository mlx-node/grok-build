use xai_grok_test_support::EnvGuard;

use super::*;

const SENTINEL: &str = "sk-status-sentinel-2a8f61";

/// A folder whose project config holds one literal, one ref and one `${VAR}`.
fn project_with_values() -> tempfile::TempDir {
    let project = tempfile::tempdir().unwrap();
    let agent_dir = project.path().join(xai_dirs::AGENT_DIR_NAME);
    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::write(
        agent_dir.join("config.toml"),
        format!(
            "[mcp_servers.gh]\ncommand = \"gh\"\nenv = {{ LIT = \"{SENTINEL}\", REF = \"secret:mcp.gh.env.REF.3f9a1c07\", VAR = \"${{HOME}}\" }}\n"
        ),
    )
    .unwrap();
    project
}

#[test]
#[serial_test::serial]
fn a_readable_store_reports_its_kind_and_protection_and_counts_literals() {
    let home = tempfile::tempdir().unwrap();
    let _home = EnvGuard::set("GROK_HOME", home.path());
    let _store = EnvGuard::set(xai_grok_secrets::STORE_ENV, "file");
    let project = project_with_values();

    let status = credentials_status(project.path());

    assert_eq!(
        (Some("file"), Some("env"), false, Some("file"), None),
        (
            status.store,
            status.reason,
            status.locked,
            status.protection,
            status.error
        )
    );
    // The project literal at least; the user config.toml may hold more.
    assert!(status.plaintext_values >= 1, "{status:?}");
    let wire = serde_json::to_string(&status).unwrap();
    assert!(wire.contains("\"plaintextValues\":"), "{wire}");
    assert!(!wire.contains(SENTINEL), "{wire}");
}

#[test]
#[serial_test::serial]
fn a_store_that_cannot_be_read_reports_its_status_code() {
    let home = tempfile::tempdir().unwrap();
    let _home = EnvGuard::set("GROK_HOME", home.path());
    std::fs::write(
        home.path().join(xai_grok_secrets::ENCRYPTED_FILE),
        "{\"v\":1}",
    )
    .unwrap();
    let _store = EnvGuard::set(xai_grok_secrets::STORE_ENV, "file");

    let status = credentials_status(home.path());

    assert_eq!(
        (Some("file"), false, Some("credentials_store_changed")),
        (status.store, status.locked, status.error)
    );
}

#[test]
#[serial_test::serial]
fn a_store_that_cannot_be_opened_names_no_store() {
    let home = tempfile::tempdir().unwrap();
    let _home = EnvGuard::set("GROK_HOME", home.path());
    let _store = EnvGuard::set(xai_grok_secrets::STORE_ENV, "bogus");

    let status = credentials_status(home.path());

    assert_eq!(
        (None, None, None, false, Some("credentials_error")),
        (
            status.store,
            status.reason,
            status.protection,
            status.locked,
            status.error
        )
    );
}

#[test]
fn protection_names_what_guards_the_values() {
    assert_eq!("file", protection(StoreKind::File));
    assert_eq!("user-readable", protection(StoreKind::Memory));
    let keychain = if cfg!(target_os = "macos") {
        "acl"
    } else {
        "user-readable"
    };
    assert_eq!(keychain, protection(StoreKind::Keychain));
}
