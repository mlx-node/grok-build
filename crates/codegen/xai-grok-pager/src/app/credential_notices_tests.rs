use super::*;

fn notices(result: serde_json::Value) -> Vec<CredentialNotice> {
    notices_from_auth_status(&result).expect("an auth status result")
}

#[test]
fn store_statuses_are_grouped_into_one_notice_each_with_what_to_run() {
    let found = notices(serde_json::json!({
        "servers": [
            { "server_name": "zeta", "status": "credentials_moved" },
            { "server_name": "alpha", "status": "credentials_moved" },
            { "server_name": "files", "status": "credentials_store_changed" },
            { "server_name": "oauth", "status": "needs_auth" },
            { "server_name": "later", "status": "some_future_status" },
        ],
        "plaintext_values": 0,
    }));

    let keys: Vec<&str> = found.iter().map(|n| n.key.as_str()).collect();
    assert_eq!(
        vec!["credentials_moved", "credentials_store_changed"],
        keys,
        "needs_auth has its own surface; unknown statuses are not guessed at"
    );
    assert!(
        found[0]
            .text
            .contains("MCP servers alpha, zeta did not start")
    );
    assert!(found[0].text.contains("mlx agent secrets rekey"));
    assert!(found[1].text.contains("mlx agent secrets reset"));
}

/// A login with no OS key store (a Windows SSH key logon, a Linux SSH login with no desktop
/// session) fails closed as `credentials_locked`, but nothing is locked: the notice says what the
/// store said.
#[test]
fn a_store_with_no_logon_session_is_not_told_to_unlock() {
    let found = notices(serde_json::json!({
        "servers": [
            { "server_name": "gh", "status": "credentials_locked", "reason": "no_session" },
            { "server_name": "linear", "status": "credentials_locked" },
        ],
        "plaintext_values": 0,
    }));

    assert_eq!(2, found.len(), "{found:?}");
    let no_session = found
        .iter()
        .find(|notice| notice.text.contains("MCP servers gh did not start"))
        .expect("a notice for gh");
    assert_eq!(
        no_session.text,
        format!(
            "MCP servers gh did not start: {}.",
            xai_grok_secrets::SecretsError::NoSession
        )
    );
    assert!(!no_session.text.contains("nlock"), "{}", no_session.text);
    let locked = found
        .iter()
        .find(|notice| notice.text.contains("MCP servers linear did not start"))
        .expect("a notice for linear");
    assert!(locked.text.contains("Unlock it"), "{}", locked.text);
    assert_ne!(no_session.key, locked.key, "each is shown once on its own");
}

/// macOS answers "locked" also when the keychain cannot show its access prompt in this session (an
/// SSH login), where unlocking alone does not help: there the notice names both ways out.
#[test]
fn a_locked_keychain_notice_names_both_ways_out_on_macos() {
    let found = notices(serde_json::json!({
        "servers": [{ "server_name": "gh", "status": "credentials_locked" }],
        "plaintext_values": 0,
    }));

    let expected = if cfg!(target_os = "macos") {
        "MCP servers gh did not start: the system keychain is locked, refused access or cannot \
         show its access prompt in this session. Unlock it (security unlock-keychain) or run mlx \
         agent from the desktop session, then restart the agent."
    } else {
        "MCP servers gh did not start: the system keychain is locked or refused access. Unlock it \
         and restart the agent."
    };
    assert_eq!(
        vec![expected],
        found.iter().map(|n| n.text.as_str()).collect::<Vec<_>>()
    );
}

#[test]
fn store_notices_and_written_values_become_notices() {
    const RESET: &str = "MCP sign-ins were reset by the credential store change; sign in again.";
    const COPY: &str =
        "A plaintext copy of your MCP sign-ins remains at /elsewhere/old.json; delete it.";
    let found = notices(serde_json::json!({
        "servers": [],
        "notices": [RESET, COPY],
        "plaintext_values": 2,
    }));

    assert_eq!(3, found.len(), "{found:?}");
    assert_eq!(RESET, found[0].text);
    assert_eq!(COPY, found[1].text);
    assert_ne!(found[0].key, found[1].key, "each is shown once on its own");
    assert_eq!("plaintext_values", found[2].key);
    assert!(found[2].text.starts_with("2 secret values are"));
    assert!(found[2].text.contains("mlx agent secrets migrate"));
}

#[test]
fn a_quiet_status_has_no_notice_and_a_wrong_shape_is_not_a_status() {
    assert!(notices(serde_json::json!({ "servers": [], "plaintext_values": 0 })).is_empty());
    assert!(notices_from_auth_status(&serde_json::json!("not an object")).is_none());
}
