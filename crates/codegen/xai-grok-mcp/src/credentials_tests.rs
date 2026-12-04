use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rmcp::transport::auth::{
    AuthError, AuthorizationManager, AuthorizationMetadata, CredentialStore as _,
    OAuthClientConfig, StoredCredentials,
};
use xai_grok_config::CredentialStoreSetting;
use xai_grok_secrets::{CredentialStore, LOCK_FILE, PLAINTEXT_FILE, open_at};

use super::*;

fn file_store(home: &Path) -> CredentialStore {
    open_at(home, CredentialStoreSetting::File).unwrap()
}

/// Loopback, so rmcp lets the manager reach the loopback token endpoint of the refresh test.
fn server_url() -> Url {
    Url::parse("http://localhost/mcp").unwrap()
}

fn creds(access: &str, refresh: Option<&str>, received_at: Option<u64>) -> StoredCredentials {
    let mut json = serde_json::json!({
        "client_id": "c",
        "token_response": {"access_token": access, "token_type": "bearer", "expires_in": 3600},
    });
    if let Some(refresh) = refresh {
        json["token_response"]["refresh_token"] = refresh.into();
    }
    if let Some(at) = received_at {
        json["token_received_at"] = at.into();
    }
    serde_json::from_value(json).unwrap()
}

fn adapter(store: &CredentialStore, server: &str) -> McpCredentialStoreAdapter {
    McpCredentialStoreAdapter::with_store(server, &server_url(), store.clone())
}

fn remove(store: &CredentialStore, server: &str) -> Result<usize, SignInRemovalError<()>> {
    remove_server_sign_ins_with_in(store, server, || Ok(()))
}

fn access(creds: &StoredCredentials) -> String {
    access_token_secret(Some(creds)).unwrap()
}

#[tokio::test]
async fn a_sign_in_round_trips_through_the_store_and_records_the_served_token() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let github = adapter(&store, "github");
    assert!(github.load().await.unwrap().is_none());

    github
        .save(creds("at-1", Some("rt-1"), Some(10)))
        .await
        .unwrap();
    let loaded = github.load().await.unwrap().expect("saved sign-in");
    assert_eq!(access(&loaded), "at-1");
    assert_eq!(github.observed().snapshot().as_deref(), Some("at-1"));

    let document = store.load().unwrap();
    assert!(
        document
            .oauth
            .contains_key(&oauth_key("github", &server_url()))
    );
    assert!(home.path().join(PLAINTEXT_FILE).exists());

    github.clear().await.unwrap();
    assert!(github.load().await.unwrap().is_none());
}

#[tokio::test]
async fn a_save_keeps_every_other_servers_sign_in() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    adapter(&store, "linear")
        .save(creds("at-linear", None, None))
        .await
        .unwrap();
    adapter(&store, "github")
        .save(creds("at-github", None, None))
        .await
        .unwrap();
    adapter(&store, "github").clear().await.unwrap();
    let linear = adapter(&store, "linear").load().await.unwrap().unwrap();
    assert_eq!(access(&linear), "at-linear");
}

#[tokio::test]
async fn a_stale_save_does_not_roll_back_a_newer_stored_sign_in() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let github = adapter(&store, "github");
    github
        .save(creds("at-new", Some("rt-new"), Some(2_000)))
        .await
        .unwrap();
    github
        .save(creds("at-old", Some("rt-old"), Some(1_000)))
        .await
        .unwrap();
    assert_eq!(access(&github.load().await.unwrap().unwrap()), "at-new");
}

#[test]
fn freshness_guard_matrix() {
    let older = creds("a", None, Some(1_000));
    let newer = creds("a", None, Some(2_000));
    let no_ts = creds("a", None, None);
    assert!(disk_entry_is_newer(Some(&newer), &older));
    assert!(!disk_entry_is_newer(Some(&older), &newer));
    assert!(!disk_entry_is_newer(Some(&older), &older), "equal: re-save");
    assert!(!disk_entry_is_newer(None, &older));
    assert!(!disk_entry_is_newer(Some(&newer), &no_ts));
    assert!(!disk_entry_is_newer(Some(&no_ts), &older));
}

#[tokio::test]
async fn a_lock_that_cannot_be_taken_fails_the_write_and_writes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    std::fs::create_dir(home.path().join(LOCK_FILE)).unwrap();
    let github = adapter(&store, "github");

    for result in [
        github.save(creds("at-1", None, None)).await,
        github.clear().await,
    ] {
        let err = result.unwrap_err();
        assert!(matches!(err, AuthError::CredentialStoreError(_)), "{err:?}");
    }
    assert!(matches!(
        remove(&store, "github"),
        Err(SignInRemovalError::NotRemoved(_))
    ));
    assert!(!home.path().join(PLAINTEXT_FILE).exists());
}

#[tokio::test]
async fn a_corrupt_store_fails_loudly_and_is_left_as_it_is() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(PLAINTEXT_FILE);
    let corrupt =
        br#"{"oauth": {"linear:http://localhost/mcp": {"client_id": "c", "token_response": {"access_token": "at-linear-secret"#;
    std::fs::write(&path, corrupt).unwrap();
    let store = file_store(home.path());
    let github = adapter(&store, "github");

    let err = github.load().await.unwrap_err();
    assert!(matches!(err, AuthError::CredentialStoreError(_)), "{err:?}");
    assert!(!err.to_string().contains("at-linear-secret"), "{err}");
    assert!(github.save(creds("at-1", None, None)).await.is_err());
    assert!(github.clear().await.is_err());
    assert!(matches!(
        remove(&store, "linear"),
        Err(SignInRemovalError::NotRemoved(_))
    ));
    assert!(
        github.acquire_refresh_guard().await.is_ok(),
        "the refresh lock is not the store"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        corrupt,
        "the other entry stays"
    );
}

#[tokio::test]
async fn an_unreadable_entry_fails_only_its_own_server() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    adapter(&store, "linear")
        .save(creds("at-linear", None, None))
        .await
        .unwrap();
    store
        .update(|document| {
            document.oauth.insert(
                oauth_key("github", &server_url()),
                OAuthEntry::from_value(&serde_json::json!({"client_id": 7, "token": "at-secret"}))
                    .unwrap(),
            );
            Ok::<_, SecretsError>(())
        })
        .unwrap();

    let err = load_sign_in_in(&store, "github", &server_url()).unwrap_err();
    assert!(matches!(err, McpCredentialError::Entry { .. }), "{err:?}");
    assert_eq!(err.status(), "credentials_error");
    assert!(!err.to_string().contains("at-secret"), "{err}");
    assert!(adapter(&store, "linear").load().await.unwrap().is_some());

    // A new sign-in replaces the unreadable entry.
    adapter(&store, "github")
        .save(creds("at-github", None, None))
        .await
        .unwrap();
    assert_eq!(
        access(&adapter(&store, "github").load().await.unwrap().unwrap()),
        "at-github"
    );
    assert!(adapter(&store, "linear").load().await.unwrap().is_some());
}

#[tokio::test]
async fn removing_a_server_drops_every_url_of_that_server_only() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    for (server, url) in [
        ("gh", "https://a.example.com/mcp"),
        ("gh", "https://b.example.com/mcp"),
        ("ghx", "https://a.example.com/mcp"),
    ] {
        let url = Url::parse(url).unwrap();
        save_sign_in_in(&store, server, &url, &creds("at", None, None)).unwrap();
    }
    assert_eq!(remove(&store, "gh").unwrap(), 2);
    let keys: Vec<String> = store.load().unwrap().oauth.keys().cloned().collect();
    assert_eq!(keys, vec!["ghx:https://a.example.com/mcp".to_string()]);
    assert_eq!(remove(&store, "gh").unwrap(), 0);
}

#[test]
fn a_failed_commit_keeps_every_sign_in() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    save_sign_in_in(&store, "gh", &server_url(), &creds("at", None, None)).unwrap();
    let before = std::fs::read(home.path().join(PLAINTEXT_FILE)).unwrap();

    let result = remove_server_sign_ins_with_in(&store, "gh", || Err("config not written"));
    assert!(
        matches!(
            result,
            Err(SignInRemovalError::Commit("config not written"))
        ),
        "{result:?}"
    );
    assert_eq!(
        std::fs::read(home.path().join(PLAINTEXT_FILE)).unwrap(),
        before
    );
    assert!(
        load_sign_in_in(&store, "gh", &server_url())
            .unwrap()
            .is_some()
    );
}

#[test]
fn an_unreadable_store_never_runs_the_commit() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join(PLAINTEXT_FILE), b"{").unwrap();
    let store = file_store(home.path());
    let mut ran = false;
    let result = remove_server_sign_ins_with_in(&store, "gh", || {
        ran = true;
        Ok::<_, ()>(())
    });
    assert!(
        matches!(result, Err(SignInRemovalError::NotRemoved(_))),
        "{result:?}"
    );
    assert!(!ran);
}

/// The commit took effect, then the store write failed: the caller must learn that the commit
/// happened while the sign-ins stayed.
#[cfg(unix)]
#[test]
fn a_store_write_that_fails_after_the_commit_is_kept_not_not_removed() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    save_sign_in_in(&store, "gh", &server_url(), &creds("at", None, None)).unwrap();
    let result = remove_server_sign_ins_with_in(&store, "gh", || {
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        Ok::<_, ()>(())
    });
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        matches!(result, Err(SignInRemovalError::Kept(_))),
        "{result:?}"
    );
    assert!(
        load_sign_in_in(&store, "gh", &server_url())
            .unwrap()
            .is_some()
    );
}

/// Entries keep the JSON shape rmcp 0.17 wrote; it must keep decoding across rmcp upgrades.
/// So this is a string literal, never JSON serialized by the current code.
#[test]
fn an_entry_in_the_rmcp_0_17_shape_still_decodes() {
    use oauth2::TokenResponse as _;

    let entry: OAuthEntry = serde_json::from_str(
        r#"{
            "client_id": "legacy-client-id",
            "token_response": {
                "access_token": "at-123",
                "token_type": "bearer",
                "expires_in": 3600,
                "refresh_token": "rt-456",
                "scope": "read write"
            },
            "granted_scopes": ["read", "write"],
            "token_received_at": 1730000000
        }"#,
    )
    .unwrap();
    let creds = decode("linear", &entry).unwrap();
    assert_eq!(creds.client_id, "legacy-client-id");
    let token = creds.token_response.as_ref().unwrap();
    assert_eq!(token.access_token().secret(), "at-123");
    assert_eq!(token.refresh_token().unwrap().secret(), "rt-456");
    assert_eq!(creds.granted_scopes, vec!["read", "write"]);
    assert_eq!(creds.token_received_at, Some(1730000000));

    let minimal: OAuthEntry =
        serde_json::from_str(r#"{"client_id": "c2", "token_response": null}"#).unwrap();
    let creds = decode("noauth", &minimal).unwrap();
    assert!(creds.token_response.is_none());
    assert!(creds.granted_scopes.is_empty());
    assert!(creds.token_received_at.is_none());
}

/// A token endpoint that rotates the refresh token on every use and rejects a spent one with
/// `invalid_grant`, like IdPs with refresh-token rotation. Slow enough that two refreshers overlap.
async fn rotating_token_endpoint() -> (String, Arc<parking_lot::Mutex<Vec<String>>>) {
    use axum::response::IntoResponse as _;

    let spent = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let current = Arc::new(tokio::sync::Mutex::new(0u32));
    let seen = Arc::clone(&spent);
    let app = axum::Router::new().route(
        "/token",
        axum::routing::post(move |body: axum::body::Bytes| {
            let seen = Arc::clone(&seen);
            let current = Arc::clone(&current);
            async move {
                let refresh = url::form_urlencoded::parse(&body)
                    .find(|(k, _)| k == "refresh_token")
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default();
                seen.lock().push(refresh.clone());
                let mut generation = current.lock().await;
                tokio::time::sleep(Duration::from_millis(200)).await;
                if refresh != format!("rt-{generation}") {
                    return (
                        axum::http::StatusCode::BAD_REQUEST,
                        axum::Json(serde_json::json!({"error": "invalid_grant"})),
                    )
                        .into_response();
                }
                *generation += 1;
                axum::Json(serde_json::json!({
                    "access_token": format!("at-{generation}"),
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "refresh_token": format!("rt-{generation}"),
                }))
                .into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/token"), spent)
}

/// One agent process: its own manager and adapter over the shared store.
async fn refresher(store: &CredentialStore, token_endpoint: &str) -> AuthorizationManager {
    let mut manager = AuthorizationManager::new(server_url().as_str())
        .await
        .unwrap();
    let mut metadata = AuthorizationMetadata::default();
    metadata.authorization_endpoint = "http://localhost/authorize".to_string();
    metadata.token_endpoint = token_endpoint.to_string();
    manager.set_metadata(metadata);
    manager
        .configure_client(OAuthClientConfig::new("c", "http://127.0.0.1:0/callback"))
        .unwrap();
    manager.set_credential_store(adapter(store, "github"));
    manager
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_refreshers_spend_the_rotating_refresh_token_once() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    save_sign_in_in(
        &store,
        "github",
        &server_url(),
        &creds("at-0", Some("rt-0"), Some(1)),
    )
    .unwrap();
    let (token_endpoint, spent) = rotating_token_endpoint().await;
    let first = refresher(&store, &token_endpoint).await;
    let second = refresher(&store, &token_endpoint).await;

    let (a, b) = tokio::join!(first.refresh_token(), second.refresh_token());
    a.expect("first refresher");
    b.expect("second refresher refreshes with the rotated token, not the spent one");

    let spent = spent.lock().clone();
    assert_eq!(spent, vec!["rt-0".to_string(), "rt-1".to_string()]);
    let stored = load_sign_in_in(&store, "github", &server_url())
        .unwrap()
        .unwrap();
    use oauth2::TokenResponse as _;
    assert_eq!(
        stored
            .token_response
            .as_ref()
            .and_then(|t| t.refresh_token())
            .map(|t| t.secret().as_str()),
        Some("rt-2")
    );
}

/// rmcp keeps the refresh guard in its future and the save runs on the blocking pool: a caller
/// that gives up during the save drops the guard while the rotated token is still unsaved. The
/// next refresher must wait for that save, not spend the old refresh token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refresh_cancelled_during_its_save_keeps_the_refresh_lock_until_the_save_lands() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    save_sign_in_in(
        &store,
        "github",
        &server_url(),
        &creds("at-0", Some("rt-0"), Some(1)),
    )
    .unwrap();
    let (token_endpoint, spent) = rotating_token_endpoint().await;
    let first = refresher(&store, &token_endpoint).await;
    let second = refresher(&store, &token_endpoint).await;

    // Hold the store lock so the first refresher's save waits inside its blocking task.
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let blocker_store = store.clone();
    let blocker = std::thread::spawn(move || {
        blocker_store.update(|_| {
            locked_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok::<_, SecretsError>(())
        })
    });
    locked_rx.recv().unwrap();

    // The token request takes 200 ms; the caller gives up while the save waits for the lock.
    let cancelled = tokio::time::timeout(Duration::from_millis(600), first.refresh_token()).await;
    assert!(
        cancelled.is_err(),
        "the first refresh was cancelled in its save"
    );
    assert_eq!(spent.lock().clone(), vec!["rt-0".to_string()]);

    let second_refresh = tokio::spawn(async move { second.refresh_token().await.map(drop) });
    tokio::time::sleep(Duration::from_millis(300)).await;
    release_tx.send(()).unwrap();
    blocker.join().unwrap().unwrap();
    second_refresh
        .await
        .unwrap()
        .expect("the second refresher spends the rotated token, not the spent one");

    assert_eq!(
        spent.lock().clone(),
        vec!["rt-0".to_string(), "rt-1".to_string()]
    );
    use oauth2::TokenResponse as _;
    let stored = load_sign_in_in(&store, "github", &server_url())
        .unwrap()
        .unwrap();
    assert_eq!(
        stored
            .token_response
            .as_ref()
            .and_then(|t| t.refresh_token())
            .map(|t| t.secret().as_str()),
        Some("rt-2")
    );
    drop(first);
}

#[tokio::test]
async fn a_refresh_lock_that_cannot_be_taken_is_a_store_error() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    std::fs::create_dir_all(home.path().join("locks")).unwrap();
    std::fs::write(home.path().join(xai_grok_secrets::REFRESH_LOCK_DIR), b"").unwrap();
    let err = adapter(&store, "github")
        .acquire_refresh_guard()
        .await
        .err()
        .expect("no refresh without the lock");
    assert!(matches!(err, AuthError::CredentialStoreError(_)), "{err:?}");
}

/// The refresh-failure classifier gates browser escalation (`force_reauth`).
/// Network-level failures (the `oauth2` crate's `Display` for request/parse errors) are transient.
/// IdP rejections and missing-credential states stay terminal and escalate.
#[test]
fn refresh_failure_transient_classification() {
    use crate::servers::mcp_refresh_failure_is_transient;

    assert!(mcp_refresh_failure_is_transient(
        &AuthError::TokenRefreshFailed("Request failed".into())
    ));
    assert!(mcp_refresh_failure_is_transient(
        &AuthError::TokenRefreshFailed("Failed to parse server response".into())
    ));
    assert!(!mcp_refresh_failure_is_transient(
        &AuthError::TokenRefreshFailed(
            "Server returned error response: invalid_grant: token revoked".into()
        )
    ));
    assert!(!mcp_refresh_failure_is_transient(
        &AuthError::TokenRefreshFailed("No refresh token available".into())
    ));
    assert!(!mcp_refresh_failure_is_transient(
        &AuthError::AuthorizationRequired
    ));
}
