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

/// Model API keys written as text in the user `config.toml` count with the MCP values; `${VAR}`,
/// refs and blank keys do not.
#[test]
#[serial_test::serial]
fn plaintext_values_count_model_api_keys() {
    let home = tempfile::tempdir().unwrap();
    let _home = EnvGuard::set("GROK_HOME", home.path());
    let _store = EnvGuard::set(xai_grok_secrets::STORE_ENV, "file");
    std::fs::write(
        home.path().join("config.toml"),
        format!(
            "[model_providers.gw]\nbase_url = \"https://gw.example/v1\"\napi_key = \"{SENTINEL}\"\n\n\
             [model.a]\napi_key = \"${{A_KEY}}\"\n\n[model.b]\napi_key = \
             \"secret:model.b.api_key.0a0b0c0d\"\n\n[model.c]\napi_key = \" \"\n"
        ),
    )
    .unwrap();
    let project = project_with_values();

    let status = credentials_status(project.path());

    assert_eq!(2, status.plaintext_values, "{status:?}");
    assert!(!serde_json::to_string(&status).unwrap().contains(SENTINEL));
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

/// The store this status opens deleted an old OAuth file that was a link: the reply tells the
/// client the reset and where the plaintext stays, once.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_status_reply_carries_the_notices_of_the_store_once() {
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("old-sign-ins.json");
    std::fs::write(&target, "{}").unwrap();
    std::os::unix::fs::symlink(
        &target,
        home.path().join(xai_grok_secrets::LEGACY_OAUTH_FILE),
    )
    .unwrap();
    let _home = EnvGuard::set("GROK_HOME", home.path());
    let _store = EnvGuard::set(xai_grok_secrets::STORE_ENV, "file");

    let status = credentials_status(home.path());

    let copy = format!(
        "A plaintext copy of your MCP sign-ins remains at {}; delete it.",
        dunce::canonicalize(&target).unwrap().display()
    );
    assert_eq!(
        vec![
            xai_grok_secrets::LEGACY_RESET_NOTICE.to_owned(),
            copy.clone()
        ],
        status.notices
    );
    let wire = serde_json::to_value(&status).unwrap();
    assert_eq!(
        serde_json::json!([xai_grok_secrets::LEGACY_RESET_NOTICE, copy]),
        wire["notices"]
    );
    let again = credentials_status(home.path());
    assert!(again.notices.is_empty(), "told once: {again:?}");
    assert!(
        serde_json::to_value(&again)
            .unwrap()
            .get("notices")
            .is_none(),
        "a reply with nothing to tell sends no notices"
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

/// The reason under a status code goes to the client only when there is one.
#[test]
fn a_finer_reason_of_the_error_goes_to_the_client() {
    let status = |error_reason| CredentialsStatus {
        store: Some("keychain"),
        reason: Some("default"),
        locked: true,
        protection: Some("user-readable"),
        plaintext_values: 0,
        error: Some("credentials_locked"),
        error_reason,
        notices: Vec::new(),
    };
    let wire = serde_json::to_value(status(Some("no_session"))).unwrap();
    assert_eq!(wire["error"], "credentials_locked", "{wire}");
    assert_eq!(wire["errorReason"], "no_session", "{wire}");
    let wire = serde_json::to_value(status(None)).unwrap();
    assert!(wire.get("errorReason").is_none(), "{wire}");
}
