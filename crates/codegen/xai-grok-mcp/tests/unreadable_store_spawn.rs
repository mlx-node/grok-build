//! Servers that need no sign-in start while the credential store cannot be read; the store error
//! is reported only for servers that need one.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use serde_json::{Value, json};
use serial_test::serial;
use xai_acp_lib::acp;
use xai_grok_mcp::servers::{McpOauthDiscovery, McpSpawnCtx, OauthInteractivity, start_mcp_server};

const API_KEY: (&str, &str) = ("x-api-key", "key-123");

/// An MCP endpoint that answers JSON-RPC, and challenges every request without `required`.
async fn spawn_server(
    required: Option<(&'static str, &'static str)>,
) -> (String, Arc<AtomicUsize>) {
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&requests);
    let app = axum::Router::new().fallback(
        move |method: axum::http::Method, headers: HeaderMap, body: axum::body::Bytes| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                if let Some((name, value)) = required
                    && headers.get(name).and_then(|v| v.to_str().ok()) != Some(value)
                {
                    return (
                        StatusCode::UNAUTHORIZED,
                        [(header::WWW_AUTHENTICATE, "Bearer")],
                    )
                        .into_response();
                }
                if method != axum::http::Method::POST {
                    return StatusCode::METHOD_NOT_ALLOWED.into_response();
                }
                let msg: Value = serde_json::from_slice(&body).unwrap_or_default();
                match msg["method"].as_str() {
                    Some("initialize") => axum::Json(json!({
                        "jsonrpc": "2.0",
                        "id": msg["id"],
                        "result": {
                            "protocolVersion": msg["params"]["protocolVersion"],
                            "capabilities": {},
                            "serverInfo": {"name": "fake", "version": "0.0.0"},
                        },
                    }))
                    .into_response(),
                    Some("server/discover") => axum::Json(json!({
                        "jsonrpc": "2.0",
                        "id": msg["id"],
                        "error": {"code": -32601, "message": "Method not found"},
                    }))
                    .into_response(),
                    Some(_) if msg.get("id").is_some() => axum::Json(json!({
                        "jsonrpc": "2.0",
                        "id": msg["id"],
                        "result": {},
                    }))
                    .into_response(),
                    _ => StatusCode::ACCEPTED.into_response(),
                }
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/mcp"), requests)
}

/// Puts a file into the test agent home for the life of the guard.
struct StoreState {
    path: PathBuf,
}

impl StoreState {
    fn write(name: &str, bytes: &[u8]) -> Self {
        xai_grok_mcp::isolate_grok_home_for_tests();
        let home = PathBuf::from(std::env::var_os("GROK_HOME").expect("isolated home"));
        let path = home.join(name);
        std::fs::write(&path, bytes).unwrap();
        Self { path }
    }

    /// The file store's document, cut off mid-token.
    fn corrupt() -> Self {
        Self::write(
            xai_grok_secrets::PLAINTEXT_FILE,
            b"{\"oauth\": {\"x\": {\"access_token\": \"tok",
        )
    }

    /// This process pinned the file store; another one moved the home to the keychain store.
    fn moved_to_keychain() -> Self {
        Self::write(xai_grok_secrets::ENCRYPTED_FILE, b"{}")
    }
}

impl Drop for StoreState {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn http(name: &str, url: &str, headers: &[(&str, &str)]) -> acp::McpServer {
    acp::McpServer::Http(
        acp::McpServerHttp::new(name, url).headers(
            headers
                .iter()
                .map(|(k, v)| acp::HttpHeader::new(*k, *v))
                .collect(),
        ),
    )
}

fn ctx(
    event_writer: &xai_grok_session_events::EventWriter,
    discovery: McpOauthDiscovery,
) -> McpSpawnCtx<'_> {
    xai_grok_mcp::isolate_grok_home_for_tests();
    McpSpawnCtx::for_session(
        "sess",
        event_writer,
        OauthInteractivity::NonInteractive,
        None,
    )
    .with_oauth_discovery(discovery)
}

const MODES: [McpOauthDiscovery; 2] = [McpOauthDiscovery::Disk, McpOauthDiscovery::Network];

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn servers_that_need_no_sign_in_start_and_answer_while_the_store_is_unreadable() {
    let event_writer = xai_grok_session_events::EventWriter::noop();
    let (open_url, _) = spawn_server(None).await;
    let (keyed_url, _) = spawn_server(Some(API_KEY)).await;
    for state in [StoreState::corrupt, StoreState::moved_to_keychain] {
        let _state = state();
        for mode in MODES {
            for server in [
                http("open", &open_url, &[]),
                http("keyed", &keyed_url, &[API_KEY]),
            ] {
                let name = xai_grok_mcp::servers::mcp_server_name(&server).to_owned();
                let client = start_mcp_server(server, None, None, None, &ctx(&event_writer, mode))
                    .await
                    .unwrap_or_else(|e| panic!("{name} ({mode:?}): {e}"));
                assert!(!client.has_auth(), "{name} ({mode:?})");
                client
                    .ensure_initialized()
                    .await
                    .unwrap_or_else(|e| panic!("{name} ({mode:?}) handshake: {e}"));
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_server_that_challenges_reports_the_store_status() {
    let event_writer = xai_grok_session_events::EventWriter::noop();
    let (url, _) = spawn_server(Some(API_KEY)).await;
    for (state, status) in [
        (
            StoreState::corrupt as fn() -> StoreState,
            "credentials_error",
        ),
        (StoreState::moved_to_keychain, "credentials_store_changed"),
    ] {
        let _state = state();
        for mode in MODES {
            let Err(err) = start_mcp_server(
                http("gated", &url, &[]),
                None,
                None,
                None,
                &ctx(&event_writer, mode),
            )
            .await
            else {
                panic!("{status} ({mode:?}): a server that challenges must not start");
            };
            assert_eq!(
                err.credential_failure().map(|failure| failure.status),
                Some(status),
                "{mode:?}: {err}"
            );
            assert!(!err.is_auth_rejection(), "{mode:?}: {err}");
            assert!(!err.to_string().contains("tok"), "{err}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn an_unreadable_entry_of_the_server_keeps_the_error_without_a_request() {
    let event_writer = xai_grok_session_events::EventWriter::noop();
    let (url, requests) = spawn_server(None).await;
    let key = format!("broken:{}", url::Url::parse(&url).unwrap());
    let document = json!({ "oauth": { key: { "token_response": 7 } } });
    let _state = StoreState::write(
        xai_grok_secrets::PLAINTEXT_FILE,
        document.to_string().as_bytes(),
    );
    let Err(err) = start_mcp_server(
        http("broken", &url, &[]),
        None,
        None,
        None,
        &ctx(&event_writer, McpOauthDiscovery::Disk),
    )
    .await
    else {
        panic!("a stored entry that cannot be read must not be replaced by no auth");
    };
    assert_eq!(
        err.credential_failure().map(|failure| failure.status),
        Some("credentials_error"),
        "{err}"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 0);
}

/// stdio servers carry no OAuth and, without `secret:` refs, never touch the store.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_stdio_server_starts_while_the_store_is_unreadable() {
    let event_writer = xai_grok_session_events::EventWriter::noop();
    for state in [StoreState::corrupt, StoreState::moved_to_keychain] {
        let _state = state();
        let server = acp::McpServer::Stdio(acp::McpServerStdio::new("cat", PathBuf::from("cat")));
        start_mcp_server(
            server,
            None,
            None,
            None,
            &ctx(&event_writer, McpOauthDiscovery::Disk),
        )
        .await
        .expect("a stdio server does not read the credential store");
    }
}
