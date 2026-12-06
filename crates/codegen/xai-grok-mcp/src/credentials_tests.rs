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

/// Remove the sign-in of the definition of `server` at [`server_url`], no other one using it.
fn remove(store: &CredentialStore, server: &str) -> Result<bool, SignInRemovalError<()>> {
    remove_sign_in_with_in(
        store,
        server,
        Some(&server_url()),
        REMOVAL_REFRESH_WAIT,
        || Ok(()),
        |_| false,
    )
}

fn sign_in(
    store: &CredentialStore,
    server: &str,
    url: &Url,
    credentials: &StoredCredentials,
) -> Result<()> {
    save_sign_in_in(store, server, url, credentials, SaveOf::SignIn)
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

#[test]
fn removing_a_definition_drops_only_the_sign_in_of_its_name_and_url() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    for (server, url) in [
        ("gh", "https://a.example.com/mcp"),
        ("gh", "https://b.example.com/mcp"),
        ("ghx", "https://a.example.com/mcp"),
        ("gh:x", "https://a.example.com/mcp"),
    ] {
        let url = Url::parse(url).unwrap();
        sign_in(&store, server, &url, &creds("at", None, None)).unwrap();
    }
    let a = Url::parse("https://a.example.com/mcp").unwrap();
    let removal = |url: Option<&Url>| {
        remove_sign_in_with_in(
            &store,
            "gh",
            url,
            REMOVAL_REFRESH_WAIT,
            || Ok::<_, ()>(()),
            |_| false,
        )
        .unwrap()
    };

    assert!(!removal(None), "a definition with no URL has no sign-in");
    assert!(removal(Some(&a)));
    let keys: Vec<String> = store.load().unwrap().oauth.keys().cloned().collect();
    assert_eq!(
        keys,
        vec![
            "gh:https://b.example.com/mcp".to_string(),
            "gh:x:https://a.example.com/mcp".to_string(),
            "ghx:https://a.example.com/mcp".to_string()
        ]
    );
    assert!(!removal(Some(&a)));
}

/// A removal waits only for a refresh of the sign-in it removes: the sign-in of the same name at
/// another URL is another definition's, and a refresh of it does not hold the removal up.
#[test]
fn a_removal_never_waits_for_a_refresh_of_the_name_at_another_url() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let other = Url::parse("http://localhost/other").unwrap();
    sign_in(&store, "gh", &server_url(), &creds("at", None, None)).unwrap();
    sign_in(&store, "gh", &other, &creds("at-other", None, None)).unwrap();
    let refreshing_other = store.lock_oauth_refresh(&oauth_key("gh", &other)).unwrap();

    let started = std::time::Instant::now();
    let removed = remove_sign_in_with_in(
        &store,
        "gh",
        Some(&server_url()),
        Duration::from_secs(5),
        || Ok::<_, ()>(()),
        |_| false,
    )
    .unwrap();
    let waited = started.elapsed();
    drop(refreshing_other);

    assert!(removed);
    assert!(waited < Duration::from_secs(2), "{waited:?}");
    assert!(load_sign_in_in(&store, "gh", &other).unwrap().is_some());
}

/// Another definition of that name at that URL still signs in with the entry: it stays. The
/// check runs after the commit, so it sees the config without the removed definition.
#[test]
fn a_sign_in_another_definition_still_uses_stays() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    sign_in(&store, "gh", &server_url(), &creds("at", None, None)).unwrap();
    let committed = std::cell::Cell::new(false);

    let removed = remove_sign_in_with_in(
        &store,
        "gh",
        Some(&server_url()),
        REMOVAL_REFRESH_WAIT,
        || {
            committed.set(true);
            Ok::<_, ()>(())
        },
        |url| {
            assert!(committed.get(), "asked before the commit");
            url == &server_url()
        },
    )
    .unwrap();

    assert!(!removed);
    assert!(
        load_sign_in_in(&store, "gh", &server_url())
            .unwrap()
            .is_some()
    );
}

#[test]
fn leftover_sign_ins_go_for_every_url_of_that_name_only() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    for (server, url) in [
        ("gh", "https://a.example.com/mcp"),
        ("gh", "https://b.example.com/mcp"),
        ("ghx", "https://a.example.com/mcp"),
        ("gh:x", "https://a.example.com/mcp"),
    ] {
        let url = Url::parse(url).unwrap();
        sign_in(&store, server, &url, &creds("at", None, None)).unwrap();
    }
    assert_eq!(
        remove_leftover_sign_ins_in(&store, "gh", REMOVAL_REFRESH_WAIT).unwrap(),
        vec![
            "https://a.example.com/mcp".to_string(),
            "https://b.example.com/mcp".to_string()
        ]
    );
    let keys: Vec<String> = store.load().unwrap().oauth.keys().cloned().collect();
    assert_eq!(
        keys,
        vec![
            "gh:x:https://a.example.com/mcp".to_string(),
            "ghx:https://a.example.com/mcp".to_string()
        ]
    );
    let written = std::fs::read(home.path().join(PLAINTEXT_FILE)).unwrap();
    assert!(
        remove_leftover_sign_ins_in(&store, "gh", REMOVAL_REFRESH_WAIT)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        std::fs::read(home.path().join(PLAINTEXT_FILE)).unwrap(),
        written
    );
}

#[test]
fn leftover_sign_ins_of_an_unreadable_store_are_an_error() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join(PLAINTEXT_FILE), b"{").unwrap();
    let store = file_store(home.path());
    assert!(remove_leftover_sign_ins_in(&store, "gh", REMOVAL_REFRESH_WAIT).is_err());
    assert_eq!(
        std::fs::read(home.path().join(PLAINTEXT_FILE)).unwrap(),
        b"{"
    );
}

/// A refresh holds its refresh lock from its load through its save. The removal waits for it, so
/// the refresh saves first and the removal takes the saved sign-in too.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_waits_for_a_refresh_in_flight_and_removes_what_it_saved() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let refresher = adapter(&store, "gh");
    refresher
        .save(creds("at-1", Some("rt-1"), Some(10)))
        .await
        .unwrap();
    let guard = refresher.acquire_refresh_guard().await.unwrap();
    assert!(refresher.load().await.unwrap().is_some());

    let (removed_tx, mut removed_rx) = tokio::sync::oneshot::channel();
    let removal = {
        let store = store.clone();
        std::thread::spawn(move || {
            let removed = remove(&store, "gh");
            let _ = removed_tx.send(());
            removed
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        removed_rx.try_recv().is_err(),
        "the removal must wait for the refresh in flight"
    );

    // The refresh saves holding its refresh lock; the removal waits on that lock without holding
    // `credentials.lock`, so neither sits out the other's timeout.
    let saved = std::time::Instant::now();
    refresher
        .save(creds("at-2", Some("rt-2"), Some(20)))
        .await
        .unwrap();
    drop(guard);
    assert!(removal.join().unwrap().unwrap());
    assert!(
        saved.elapsed() < REMOVAL_REFRESH_WAIT / 2,
        "the save and the removal waited on each other: {:?}",
        saved.elapsed()
    );
    assert!(refresher.load().await.unwrap().is_none());
}

/// rmcp saves once per refresh guard. A save that comes after it, while the guard's lock is still
/// held (a cancelled refresh's save on the blocking pool keeps it), is a sign-in: it is stored
/// even though the refresh found its entry removed.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_first_save_under_a_refresh_guard_is_the_refresh() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let refresher = adapter(&store, "gh");
    let guard = refresher.acquire_refresh_guard().await.unwrap();

    refresher
        .save(creds("at-refresh", Some("rt-1"), Some(10)))
        .await
        .unwrap();
    assert!(
        refresher.load().await.unwrap().is_none(),
        "a refresh never creates its entry"
    );
    refresher
        .save(creds("at-sign-in", Some("rt-2"), Some(20)))
        .await
        .unwrap();
    drop(guard);
    assert_eq!(
        access(&refresher.load().await.unwrap().unwrap()),
        "at-sign-in"
    );
}

/// A refresh that outlasts the removal's wait saves after the removal: the sign-in stays gone,
/// for a delete and for a leftover removal alike. A new sign-in (no refresh) still saves.
#[tokio::test(flavor = "multi_thread")]
async fn a_refresh_that_saves_after_a_removal_never_brings_the_sign_in_back() {
    type Removal = fn(&CredentialStore) -> usize;
    let removals: [Removal; 2] = [
        |store| {
            usize::from(
                remove_sign_in_with_in(
                    store,
                    "gh",
                    Some(&server_url()),
                    Duration::from_millis(100),
                    || Ok::<_, ()>(()),
                    |_| false,
                )
                .unwrap(),
            )
        },
        |store| {
            remove_leftover_sign_ins_in(store, "gh", Duration::from_millis(100))
                .unwrap()
                .len()
        },
    ];
    for removal in removals {
        let home = tempfile::tempdir().unwrap();
        let store = file_store(home.path());
        let refresher = adapter(&store, "gh");
        refresher
            .save(creds("at-1", Some("rt-1"), Some(10)))
            .await
            .unwrap();
        let guard = refresher.acquire_refresh_guard().await.unwrap();
        assert!(refresher.load().await.unwrap().is_some());

        let removed = {
            let store = store.clone();
            tokio::task::spawn_blocking(move || removal(&store))
                .await
                .unwrap()
        };
        assert_eq!(removed, 1);
        refresher
            .save(creds("at-2", Some("rt-2"), Some(20)))
            .await
            .unwrap();
        drop(guard);
        assert!(
            refresher.load().await.unwrap().is_none(),
            "the refresh's save brought a removed sign-in back"
        );

        refresher
            .save(creds("at-3", Some("rt-3"), Some(30)))
            .await
            .unwrap();
        assert_eq!(access(&refresher.load().await.unwrap().unwrap()), "at-3");
    }
}

/// A sign-in made while a refresh is in flight (another process, or a new sign-in after a reset)
/// is newer than the refresh: the refresh's save, though stamped later, must not replace it.
#[tokio::test(flavor = "multi_thread")]
async fn a_refresh_never_replaces_a_sign_in_made_during_it() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let refresher = adapter(&store, "gh");
    refresher
        .save(creds("at-1", Some("rt-1"), Some(10)))
        .await
        .unwrap();
    let guard = refresher.acquire_refresh_guard().await.unwrap();
    assert!(refresher.load().await.unwrap().is_some());

    adapter(&store, "gh")
        .save(creds("at-sign-in", Some("rt-sign-in"), Some(20)))
        .await
        .unwrap();
    refresher
        .save(creds("at-2", Some("rt-2"), Some(30)))
        .await
        .unwrap();
    drop(guard);
    assert_eq!(
        access(&refresher.load().await.unwrap().unwrap()),
        "at-sign-in"
    );

    let guard = refresher.acquire_refresh_guard().await.unwrap();
    assert!(refresher.load().await.unwrap().is_some());
    refresher
        .save(creds("at-3", Some("rt-3"), Some(40)))
        .await
        .unwrap();
    drop(guard);
    assert_eq!(
        access(&refresher.load().await.unwrap().unwrap()),
        "at-3",
        "a refresh of the entry it loaded saves"
    );
}

fn with_issuer(mut credentials: StoredCredentials, issuer: &str) -> StoredCredentials {
    credentials.issuer = Some(issuer.to_string());
    credentials
}

/// rmcp drops a sign-in bound to an authorization server that is no longer the server's: the
/// entry it loaded goes.
#[tokio::test]
async fn an_issuer_change_clears_the_sign_in_it_loaded() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    sign_in(
        &store,
        "gh",
        &server_url(),
        &with_issuer(creds("at-1", Some("rt-1"), Some(10)), "https://old.example"),
    )
    .unwrap();
    let mut manager = AuthorizationManager::new(server_url().as_str())
        .await
        .unwrap();
    let mut metadata = AuthorizationMetadata::default();
    metadata.authorization_endpoint = "https://new.example/authorize".to_string();
    metadata.token_endpoint = "https://new.example/token".to_string();
    metadata.issuer = Some("https://new.example".to_string());
    manager.set_metadata(metadata);
    manager.set_credential_store(adapter(&store, "gh"));

    assert!(!manager.initialize_from_store().await.unwrap());

    assert!(
        load_sign_in_in(&store, "gh", &server_url())
            .unwrap()
            .is_none()
    );
}

/// Pairs of a loaded sign-in and a different one saved after the load, each told apart by one
/// stored field alone. rmcp stamps `token_received_at` in whole seconds, and a provider may issue
/// no refresh token, so two sign-ins made in one second differ only in their access tokens.
fn sign_ins_saved_after_a_load() -> [(StoredCredentials, StoredCredentials); 4] {
    [
        (
            creds("at-1", Some("rt-1"), Some(10)),
            creds("at-2", Some("rt-2"), Some(10)),
        ),
        (
            creds("at-1", Some("rt-1"), Some(10)),
            creds("at-2", Some("rt-1"), Some(20)),
        ),
        (
            creds("at-1", Some("rt-1"), Some(10)),
            creds("at-2", None, Some(10)),
        ),
        (creds("at-1", None, Some(10)), creds("at-2", None, Some(10))),
    ]
}

/// The clear after an issuer change comes after its load and a discovery round trip: a sign-in
/// saved in between (another process, or this one's browser flow) is not the entry it found
/// stale, and stays. Each stored field that tells two sign-ins apart is checked on its own.
#[tokio::test]
async fn a_clear_keeps_a_sign_in_made_after_its_load() {
    for (loaded, newer) in sign_ins_saved_after_a_load() {
        let home = tempfile::tempdir().unwrap();
        let store = file_store(home.path());
        sign_in(&store, "gh", &server_url(), &loaded).unwrap();
        let clearing = adapter(&store, "gh");
        assert_eq!(access(&clearing.load().await.unwrap().unwrap()), "at-1");
        store
            .update(|document| {
                document.oauth.insert(
                    oauth_key("gh", &server_url()),
                    OAuthEntry::from_value(&newer).unwrap(),
                );
                Ok::<_, SecretsError>(())
            })
            .unwrap();

        clearing.clear().await.unwrap();

        let stored = load_sign_in_in(&store, "gh", &server_url())
            .unwrap()
            .expect("the newer sign-in stays");
        assert_eq!(access(&stored), "at-2");
    }

    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    sign_in(
        &store,
        "gh",
        &server_url(),
        &creds("at-1", Some("rt-1"), Some(10)),
    )
    .unwrap();
    let never_loaded = adapter(&store, "gh");
    never_loaded.clear().await.unwrap();
    assert!(
        load_sign_in_in(&store, "gh", &server_url())
            .unwrap()
            .is_some(),
        "a clear with nothing loaded removes nothing"
    );
}

/// A client ID that is a metadata URL (CIMD) is portable across authorization servers.
const PORTABLE_CLIENT_ID: &str = "https://client.example/metadata.json";

fn with_client_id(mut credentials: StoredCredentials, client_id: &str) -> StoredCredentials {
    credentials.client_id = client_id.to_string();
    credentials
}

/// rmcp's issuer-change step for a portable client ID: it saves the client ID alone, with no
/// tokens, over the sign-in it loaded.
fn tokens_dropped() -> StoredCredentials {
    StoredCredentials::new(PORTABLE_CLIENT_ID.to_string(), None, Vec::new(), None)
        .with_issuer(Some("https://new.example".to_string()))
}

/// rmcp keeps a portable client ID across an issuer change and drops the tokens of the sign-in it
/// loaded.
#[tokio::test]
async fn an_issuer_change_drops_the_tokens_it_loaded_and_keeps_a_portable_client_id() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let stale = with_issuer(creds("at-1", Some("rt-1"), Some(10)), "https://old.example");
    sign_in(
        &store,
        "gh",
        &server_url(),
        &with_client_id(stale, PORTABLE_CLIENT_ID),
    )
    .unwrap();
    let mut manager = AuthorizationManager::new(server_url().as_str())
        .await
        .unwrap();
    let mut metadata = AuthorizationMetadata::default();
    metadata.authorization_endpoint = "https://new.example/authorize".to_string();
    metadata.token_endpoint = "https://new.example/token".to_string();
    metadata.issuer = Some("https://new.example".to_string());
    manager.set_metadata(metadata);
    manager.set_credential_store(adapter(&store, "gh"));

    assert!(!manager.initialize_from_store().await.unwrap());

    let stored = load_sign_in_in(&store, "gh", &server_url())
        .unwrap()
        .expect("the client ID stays");
    assert_eq!(stored.client_id, PORTABLE_CLIENT_ID);
    assert!(stored.token_response.is_none(), "the stale tokens are gone");
    assert_eq!(stored.issuer.as_deref(), Some("https://new.example"));
}

/// The save that drops the tokens of a portable client ID after an issuer change comes after its
/// load, like the clear: a sign-in saved in between stays, and a sign-in removed in between is not
/// written back as a client ID alone.
#[tokio::test]
async fn an_issuer_change_keeps_a_sign_in_made_after_its_load() {
    for (loaded, newer) in sign_ins_saved_after_a_load() {
        let home = tempfile::tempdir().unwrap();
        let store = file_store(home.path());
        let loaded = with_client_id(loaded, PORTABLE_CLIENT_ID);
        sign_in(&store, "gh", &server_url(), &loaded).unwrap();
        let dropping = adapter(&store, "gh");
        assert_eq!(access(&dropping.load().await.unwrap().unwrap()), "at-1");
        store
            .update(|document| {
                document.oauth.insert(
                    oauth_key("gh", &server_url()),
                    OAuthEntry::from_value(&newer).unwrap(),
                );
                Ok::<_, SecretsError>(())
            })
            .unwrap();

        dropping.save(tokens_dropped()).await.unwrap();

        let stored = load_sign_in_in(&store, "gh", &server_url())
            .unwrap()
            .expect("the newer sign-in stays");
        assert_eq!(access(&stored), "at-2");
    }

    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let loaded = with_client_id(creds("at-1", Some("rt-1"), Some(10)), PORTABLE_CLIENT_ID);
    sign_in(&store, "gh", &server_url(), &loaded).unwrap();
    let dropping = adapter(&store, "gh");
    assert!(dropping.load().await.unwrap().is_some());
    remove(&store, "gh").unwrap();
    dropping.save(tokens_dropped()).await.unwrap();
    assert!(
        load_sign_in_in(&store, "gh", &server_url())
            .unwrap()
            .is_none(),
        "a removed sign-in stays removed"
    );
}

/// A save with no tokens from an adapter whose loads found no sign-in drops nothing: it is stored
/// as it is (a client ID alone).
#[tokio::test]
async fn a_save_with_no_tokens_after_no_sign_in_was_loaded_is_stored() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let saving = adapter(&store, "gh");

    saving.save(tokens_dropped()).await.unwrap();
    assert!(saving.load().await.unwrap().is_some());
    let other = adapter(&store, "gh");
    assert!(other.load().await.unwrap().is_some());

    let fresh = adapter(&store, "other");
    assert!(fresh.load().await.unwrap().is_none());
    fresh.save(tokens_dropped()).await.unwrap();

    let stored = load_sign_in_in(&store, "other", &server_url())
        .unwrap()
        .expect("stored");
    assert_eq!(stored.client_id, PORTABLE_CLIENT_ID);
}

/// An entry that turned unreadable while a refresh was in flight was written by someone else
/// meanwhile: the refresh's save leaves it as it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_refresh_never_replaces_an_entry_that_turned_unreadable_during_it() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    let refresher = adapter(&store, "gh");
    refresher
        .save(creds("at-1", Some("rt-1"), Some(10)))
        .await
        .unwrap();
    let guard = refresher.acquire_refresh_guard().await.unwrap();
    assert!(refresher.load().await.unwrap().is_some());

    store
        .update(|document| {
            document.oauth.insert(
                oauth_key("gh", &server_url()),
                OAuthEntry::from_value(&serde_json::json!({"client_id": 7})).unwrap(),
            );
            Ok::<_, SecretsError>(())
        })
        .unwrap();
    refresher
        .save(creds("at-2", Some("rt-2"), Some(30)))
        .await
        .unwrap();
    drop(guard);

    let err = load_sign_in_in(&store, "gh", &server_url()).unwrap_err();
    assert!(matches!(err, McpCredentialError::Entry { .. }), "{err:?}");
}

#[test]
fn a_failed_commit_keeps_every_sign_in() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    sign_in(&store, "gh", &server_url(), &creds("at", None, None)).unwrap();
    let before = std::fs::read(home.path().join(PLAINTEXT_FILE)).unwrap();

    let result = remove_sign_in_with_in(
        &store,
        "gh",
        Some(&server_url()),
        REMOVAL_REFRESH_WAIT,
        || Err("config not written"),
        |_| false,
    );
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
    let result = remove_sign_in_with_in(
        &store,
        "gh",
        Some(&server_url()),
        REMOVAL_REFRESH_WAIT,
        || {
            ran = true;
            Ok::<_, ()>(())
        },
        |_| false,
    );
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
    sign_in(&store, "gh", &server_url(), &creds("at", None, None)).unwrap();
    let result = remove_sign_in_with_in(
        &store,
        "gh",
        Some(&server_url()),
        REMOVAL_REFRESH_WAIT,
        || {
            std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
            Ok::<_, ()>(())
        },
        |_| false,
    );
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
/// A request is answered in full even when its client hangs up, as an IdP does.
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
            let answer = async move {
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
            };
            async move { tokio::spawn(answer).await.unwrap() }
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
    sign_in(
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
    sign_in(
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

fn shared(manager: AuthorizationManager) -> crate::token_task::SharedManager {
    Arc::new(tokio::sync::Mutex::new(manager))
}

fn stored_refresh_token(store: &CredentialStore) -> Option<String> {
    use oauth2::TokenResponse as _;
    load_sign_in_in(store, "github", &server_url())
        .unwrap()
        .and_then(|c| c.token_response)
        .and_then(|t| t.refresh_token().map(|r| r.secret().clone()))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// Polls `work` until the token endpoint has received `requests` refresh requests, then drops it:
/// the caller gives up while the identity provider is still answering.
async fn cancel_once_the_endpoint_has(
    work: impl std::future::Future,
    spent: &parking_lot::Mutex<Vec<String>>,
    requests: usize,
) {
    tokio::pin!(work);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while spent.lock().len() < requests {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the token request never arrived"
        );
        tokio::select! {
            _ = &mut work => panic!("finished before the token endpoint answered"),
            () = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    }
}

/// The next refresher, in another process, must find the rotated token and spend it, not the
/// spent one.
async fn next_refresh_spends_the_rotated_token(
    store: &CredentialStore,
    token_endpoint: &str,
    spent: &parking_lot::Mutex<Vec<String>>,
) {
    refresher(store, token_endpoint)
        .await
        .refresh_token()
        .await
        .expect("the next refresher spends the rotated token, not the spent one");
    assert_eq!(
        spent.lock().clone(),
        vec!["rt-0".to_string(), "rt-1".to_string()]
    );
    assert_eq!(stored_refresh_token(store).as_deref(), Some("rt-2"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refresh_cancelled_during_its_token_request_still_saves_the_rotated_token() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    sign_in(
        &store,
        "github",
        &server_url(),
        &creds("at-0", Some("rt-0"), Some(1)),
    )
    .unwrap();
    let (token_endpoint, spent) = rotating_token_endpoint().await;
    let manager = shared(refresher(&store, &token_endpoint).await);

    cancel_once_the_endpoint_has(crate::token_task::refresh(&manager), &spent, 1).await;

    next_refresh_spends_the_rotated_token(&store, &token_endpoint, &spent).await;
}

/// Holds the store lock on a thread of its own until the returned sender is used or dropped.
fn hold_store_lock(
    store: &CredentialStore,
) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let store = store.clone();
    let holder = std::thread::spawn(move || {
        store
            .update(|_| {
                locked_tx.send(()).unwrap();
                let _ = release_rx.recv();
                Ok::<_, SecretsError>(())
            })
            .unwrap();
    });
    locked_rx.recv().unwrap();
    (release_tx, holder)
}

/// The process exits while a refresh whose caller is gone has its rotated token but has not saved
/// it yet: the exit waits for the save. A refresh whose save cannot land is given up on at the
/// bound, and the exit goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_exit_waits_for_a_refresh_to_save_and_never_past_its_bound() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    sign_in(
        &store,
        "github",
        &server_url(),
        &creds("at-0", Some("rt-0"), Some(1)),
    )
    .unwrap();
    let (token_endpoint, spent) = rotating_token_endpoint().await;
    let manager = shared(refresher(&store, &token_endpoint).await);

    let (release, holder) = hold_store_lock(&store);
    cancel_once_the_endpoint_has(crate::token_task::refresh(&manager), &spent, 1).await;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        drop(release);
    });
    tokio::task::spawn_blocking(|| crate::token_task::wait_for_running(Duration::from_secs(5)))
        .await
        .unwrap();
    assert_eq!(
        stored_refresh_token(&store).as_deref(),
        Some("rt-1"),
        "the exit waited for the save"
    );
    holder.join().unwrap();

    let (release, holder) = hold_store_lock(&store);
    cancel_once_the_endpoint_has(crate::token_task::refresh(&manager), &spent, 2).await;
    let started = std::time::Instant::now();
    let all_done = tokio::task::spawn_blocking(|| {
        crate::token_task::wait_for_running(Duration::from_millis(300))
    })
    .await
    .unwrap();
    let waited = started.elapsed();
    drop(release);
    holder.join().unwrap();
    assert!(!all_done, "the stuck save was still running");
    assert!(
        waited >= Duration::from_millis(300) && waited < Duration::from_secs(2),
        "{waited:?}"
    );
    tokio::task::spawn_blocking(|| crate::token_task::wait_for_running(Duration::from_secs(5)))
        .await
        .unwrap();
    assert_eq!(stored_refresh_token(&store).as_deref(), Some("rt-2"));
}

/// Each session runs on a runtime of its own, which goes with the session. A refresh it started
/// and gave up on still saves, also when the exit waits only after the session is gone.
#[test]
fn a_refresh_outlives_the_session_runtime_that_started_it() {
    let endpoint = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    sign_in(
        &store,
        "github",
        &server_url(),
        &creds("at-0", Some("rt-0"), Some(1)),
    )
    .unwrap();
    let (token_endpoint, spent) = endpoint.block_on(rotating_token_endpoint());

    let session = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    session.block_on(async {
        let manager = shared(refresher(&store, &token_endpoint).await);
        cancel_once_the_endpoint_has(crate::token_task::refresh(&manager), &spent, 1).await;
    });
    drop(session);

    crate::token_task::wait_for_running(Duration::from_secs(5));
    assert_eq!(stored_refresh_token(&store).as_deref(), Some("rt-1"));
}

/// rmcp's own refresh, with a new sign-in saved while its token request is in flight: the sign-in
/// stays, although the refresh stamps its save with a later time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_saved_during_an_rmcp_refresh_stays() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    sign_in(
        &store,
        "github",
        &server_url(),
        &creds("at-0", Some("rt-0"), Some(1)),
    )
    .unwrap();
    let (token_endpoint, spent) = rotating_token_endpoint().await;
    let manager = refresher(&store, &token_endpoint).await;

    let refresh = tokio::spawn(async move { manager.refresh_token().await.map(drop) });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while spent.lock().is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the token request never arrived"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    sign_in(
        &store,
        "github",
        &server_url(),
        &creds("at-new", Some("rt-new"), Some(now_secs())),
    )
    .unwrap();
    refresh.await.unwrap().unwrap();

    assert_eq!(stored_refresh_token(&store).as_deref(), Some("rt-new"));
}

/// An MCP endpoint that accepts one bearer token and answers every other with a 401 challenge.
#[derive(Clone)]
struct ChallengingEndpoint {
    accepts: &'static str,
    seen: Arc<parking_lot::Mutex<Vec<Option<String>>>>,
}

impl ChallengingEndpoint {
    fn new(accepts: &'static str) -> Self {
        Self {
            accepts,
            seen: Arc::default(),
        }
    }

    fn answer(
        &self,
        auth_token: Option<String>,
    ) -> Result<(), rmcp::transport::streamable_http_client::StreamableHttpError<std::io::Error>>
    {
        use rmcp::transport::streamable_http_client::{AuthRequiredError, StreamableHttpError};
        let accepted = auth_token.as_deref() == Some(self.accepts);
        self.seen.lock().push(auth_token);
        if accepted {
            Ok(())
        } else {
            Err(StreamableHttpError::AuthRequired(AuthRequiredError::new(
                "Bearer".to_string(),
            )))
        }
    }
}

impl rmcp::transport::streamable_http_client::StreamableHttpClient for ChallengingEndpoint {
    type Error = std::io::Error;

    async fn post_message(
        &self,
        _uri: Arc<str>,
        _message: rmcp::model::ClientJsonRpcMessage,
        _session_id: Option<Arc<str>>,
        auth_token: Option<String>,
        _custom_headers: std::collections::HashMap<http::HeaderName, http::HeaderValue>,
    ) -> Result<
        rmcp::transport::streamable_http_client::StreamableHttpPostResponse,
        rmcp::transport::streamable_http_client::StreamableHttpError<Self::Error>,
    > {
        self.answer(auth_token)
            .map(|()| rmcp::transport::streamable_http_client::StreamableHttpPostResponse::Accepted)
    }

    async fn delete_session(
        &self,
        _uri: Arc<str>,
        _session_id: Arc<str>,
        auth_token: Option<String>,
        _custom_headers: std::collections::HashMap<http::HeaderName, http::HeaderValue>,
    ) -> Result<(), rmcp::transport::streamable_http_client::StreamableHttpError<Self::Error>> {
        self.answer(auth_token)
    }

    async fn get_stream(
        &self,
        _uri: Arc<str>,
        _session_id: Option<Arc<str>>,
        _last_event_id: Option<String>,
        auth_token: Option<String>,
        _custom_headers: std::collections::HashMap<http::HeaderName, http::HeaderValue>,
    ) -> Result<
        futures::stream::BoxStream<'static, Result<sse_stream::Sse, sse_stream::Error>>,
        rmcp::transport::streamable_http_client::StreamableHttpError<Self::Error>,
    > {
        self.answer(auth_token)
            .map(|()| Box::pin(futures::stream::empty()) as _)
    }
}

fn ping() -> rmcp::model::ClientJsonRpcMessage {
    rmcp::model::ClientJsonRpcMessage::request(
        rmcp::model::ClientRequest::PingRequest(Default::default()),
        rmcp::model::RequestId::Number(1),
    )
}

async fn post(
    client: &crate::oauth_http_client::OAuthHttpClient<ChallengingEndpoint>,
) -> Result<(), rmcp::transport::streamable_http_client::StreamableHttpError<std::io::Error>> {
    use rmcp::transport::streamable_http_client::StreamableHttpClient as _;
    client
        .post_message(
            Arc::from("http://localhost/mcp"),
            ping(),
            None,
            None,
            Default::default(),
        )
        .await
        .map(drop)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rejected_token_is_refreshed_once_and_the_request_retried_with_the_new_one() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    sign_in(
        &store,
        "github",
        &server_url(),
        &creds("at-0", Some("rt-0"), Some(now_secs())),
    )
    .unwrap();
    let (token_endpoint, spent) = rotating_token_endpoint().await;
    let endpoint = ChallengingEndpoint::new("at-1");
    let client = crate::oauth_http_client::OAuthHttpClient::new(
        endpoint.clone(),
        shared(refresher(&store, &token_endpoint).await),
    );

    post(&client)
        .await
        .expect("the retry with at-1 is accepted");

    assert_eq!(
        endpoint.seen.lock().clone(),
        vec![Some("at-0".to_string()), Some("at-1".to_string())]
    );
    assert_eq!(spent.lock().clone(), vec!["rt-0".to_string()]);
    assert_eq!(stored_refresh_token(&store).as_deref(), Some("rt-1"));
}

/// The server rejected the access token; the request is cancelled while its refresh waits for the
/// token endpoint.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_cancelled_during_its_refresh_after_a_401_still_saves_the_rotated_token() {
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    sign_in(
        &store,
        "github",
        &server_url(),
        &creds("at-0", Some("rt-0"), Some(now_secs())),
    )
    .unwrap();
    let (token_endpoint, spent) = rotating_token_endpoint().await;
    let client = crate::oauth_http_client::OAuthHttpClient::new(
        ChallengingEndpoint::new("at-1"),
        shared(refresher(&store, &token_endpoint).await),
    );

    cancel_once_the_endpoint_has(post(&client), &spent, 1).await;

    next_refresh_spends_the_rotated_token(&store, &token_endpoint, &spent).await;
}

/// The stored access token expired; the request is cancelled while the refresh it starts before
/// sending waits for the token endpoint.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_cancelled_during_its_refresh_of_an_expired_token_still_saves_the_rotated_token()
{
    let home = tempfile::tempdir().unwrap();
    let store = file_store(home.path());
    sign_in(
        &store,
        "github",
        &server_url(),
        &creds("at-0", Some("rt-0"), Some(1)),
    )
    .unwrap();
    let (token_endpoint, spent) = rotating_token_endpoint().await;
    let client = crate::oauth_http_client::OAuthHttpClient::new(
        ChallengingEndpoint::new("at-1"),
        shared(refresher(&store, &token_endpoint).await),
    );

    cancel_once_the_endpoint_has(post(&client), &spent, 1).await;

    next_refresh_spends_the_rotated_token(&store, &token_endpoint, &spent).await;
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
