//! `secret:` refs resolve at spawn only for the agent's own definitions, only with the value's
//! origin and destination, and the value never shows in a log line, an error or `Debug`.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use serde_json::{Value, json};
use serial_test::serial;
use xai_acp_lib::acp;
use xai_grok_config::mcp_servers::{
    RefPlace, SecretBinding, SecretBindings, SecretOrigin, SecretRef, SessionMcpServer,
    SessionMcpTier, encode_query_value, http_secret_dest, stdio_secret_dest,
};
use xai_grok_mcp::servers::{
    McpClient, McpClientEvent, McpError, McpOauthDiscovery, McpSpawnCtx, OauthInteractivity,
    start_mcp_server,
};
use xai_grok_secrets::{SecretsError, StoredValue};
use zeroize::Zeroizing;

const SENTINEL: &str = "sk-spawn-sentinel-5c1e0b77";
const KEY_REF: &str = "secret:mcp.linear.header.X-Api-Key.a1b2c3d4";
const TOKEN_REF: &str = "secret:mcp.writer.env.TOKEN.0badc0de";
const USER_AGENT_REF: &str = "secret:mcp.linear.header.User-Agent.c0ffee01";

/// Every log line of this test binary, at every level, including `log` records.
fn captured_logs() -> &'static Mutex<Vec<u8>> {
    static LOGS: OnceLock<&'static Mutex<Vec<u8>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        let logs: &'static Mutex<Vec<u8>> = Box::leak(Box::new(Mutex::new(Vec::new())));
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || LogWriter(logs))
            .try_init()
            .expect("the only subscriber of this test binary");
        logs
    })
}

struct LogWriter(&'static Mutex<Vec<u8>>);

impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log buffer").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn assert_no_value_logged() {
    let logs = String::from_utf8_lossy(&captured_logs().lock().expect("log buffer")).into_owned();
    assert!(
        !logs.is_empty(),
        "the spawn logged nothing: capture is broken"
    );
    assert!(!logs.contains(SENTINEL), "a secret value reached the log");
}

/// An MCP endpoint that answers JSON-RPC only when `x-api-key` is [`SENTINEL`].
async fn spawn_keyed_server() -> (String, Arc<AtomicUsize>) {
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&requests);
    let app = axum::Router::new().fallback(
        move |method: axum::http::Method, headers: HeaderMap, body: axum::body::Bytes| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some(SENTINEL) {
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
                            "serverInfo": {"name": "keyed", "version": "0.0.0"},
                        },
                    }))
                    .into_response(),
                    Some(_) if msg.get("id").is_some() => axum::Json(json!({
                        "jsonrpc": "2.0",
                        "id": msg["id"],
                        "error": {"code": -32601, "message": "Method not found"},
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

fn http(url: &str, headers: &[(&str, &str)]) -> acp::McpServer {
    acp::McpServer::Http(
        acp::McpServerHttp::new("linear", url).headers(
            headers
                .iter()
                .map(|&(k, v)| acp::HttpHeader::new(k, v))
                .collect(),
        ),
    )
}

fn agent_loaded(server: &acp::McpServer, origin: SecretOrigin, key: &str) -> SessionMcpServer {
    SessionMcpServer {
        server: server.clone(),
        tier: SessionMcpTier::Native,
        secrets: SecretBinding {
            origin,
            ref_places: BTreeSet::from([RefPlace::Value(key.to_owned())]),
        },
    }
}

/// Store [`SENTINEL`] under `secret_ref` in the test home's file store.
fn store_value(secret_ref: &str, server: &str, origin: &str, dest: &str) {
    store_text(secret_ref, SENTINEL, server, origin, dest);
}

/// Store `value` under `secret_ref` in the test home's file store.
fn store_text(secret_ref: &str, value: &str, server: &str, origin: &str, dest: &str) {
    xai_grok_mcp::isolate_grok_home_for_tests();
    let id = SecretRef::parse(secret_ref).expect("ref").id();
    xai_grok_secrets::open_default()
        .expect("store")
        .update(|document| {
            document.values.insert(
                id,
                StoredValue {
                    value: Zeroizing::new(value.to_owned()),
                    origin: origin.to_owned(),
                    server: server.to_owned(),
                    dest: dest.to_owned(),
                    created_at: 1,
                },
            );
            Ok::<_, SecretsError>(())
        })
        .expect("store the value");
}

async fn start(server: acp::McpServer, bindings: &SecretBindings) -> Result<McpClient, McpError> {
    start_with_events(
        server,
        bindings,
        &xai_grok_session_events::EventWriter::noop(),
    )
    .await
}

async fn start_with_events(
    server: acp::McpServer,
    bindings: &SecretBindings,
    event_writer: &xai_grok_session_events::EventWriter,
) -> Result<McpClient, McpError> {
    let ctx = McpSpawnCtx::for_session(
        "sess",
        event_writer,
        OauthInteractivity::NonInteractive,
        None,
    )
    .with_oauth_discovery(McpOauthDiscovery::Disk)
    .with_secret_bindings(bindings);
    start_mcp_server(server, None, None, None, &ctx).await
}

/// The status of a refused spawn, after checking its error never carries the value.
fn refusal(result: Result<McpClient, McpError>) -> &'static str {
    let Err(error) = result else {
        panic!("the spawn must be refused");
    };
    for text in [error.to_string(), format!("{error:?}")] {
        assert!(!text.contains(SENTINEL), "{text}");
    }
    error
        .credential_failure()
        .expect("a credential failure")
        .status
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn an_http_header_ref_resolves_only_for_its_own_definition_origin_and_destination() {
    captured_logs();
    let (url, requests) = spawn_keyed_server().await;
    let (other_url, other_requests) = spawn_keyed_server().await;
    let dest = http_secret_dest(&url).expect("dest");
    store_value(KEY_REF, "linear", "user", &dest);
    let server = http(&url, &[("X-Api-Key", KEY_REF)]);
    let user = SecretBindings::new([agent_loaded(&server, SecretOrigin::UserToml, "X-Api-Key")]);

    let client = start(server.clone(), &user).await.expect("resolves");
    client
        .ensure_initialized()
        .await
        .expect("the endpoint accepted the stored key");
    assert!(requests.load(Ordering::SeqCst) > 0);
    drop(client);
    let after_success = requests.load(Ordering::SeqCst);

    // A client copy that differs by one header is not the agent's definition.
    let client_copy = http(&url, &[("X-Api-Key", KEY_REF), ("X-Extra", "1")]);
    assert_eq!("needs_secret", refusal(start(client_copy, &user).await));

    // No bindings at all: a server the agent never loaded.
    assert_eq!(
        "needs_secret",
        refusal(start(server.clone(), &SecretBindings::default()).await)
    );

    // The same definition loaded from a project config, or from `.mcp.json`.
    for origin in [
        SecretOrigin::ProjectToml {
            root: PathBuf::from("/some/clone"),
        },
        SecretOrigin::McpJson,
    ] {
        let bindings = SecretBindings::new([agent_loaded(&server, origin, "X-Api-Key")]);
        assert_eq!(
            "needs_secret",
            refusal(start(server.clone(), &bindings).await)
        );
    }

    // The agent's own definition, but it points the value at another port.
    let moved = http(&other_url, &[("X-Api-Key", KEY_REF)]);
    let bindings = SecretBindings::new([agent_loaded(&moved, SecretOrigin::UserToml, "X-Api-Key")]);
    assert_eq!("needs_secret", refusal(start(moved, &bindings).await));

    assert_eq!(after_success, requests.load(Ordering::SeqCst));
    assert_eq!(0, other_requests.load(Ordering::SeqCst));
    assert_no_value_logged();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_stdio_env_ref_reaches_the_child_and_a_copy_with_one_more_arg_does_not() {
    captured_logs();
    let dir = tempfile::tempdir().expect("out dir");
    let out = dir.path().join("token");
    let script = format!("printf %s \"$TOKEN\" > '{}'", out.display());
    let args = vec!["-c".to_owned(), script];
    store_value(
        TOKEN_REF,
        "writer",
        "user",
        &stdio_secret_dest(std::path::Path::new("sh"), &args),
    );
    let server = acp::McpServer::Stdio(
        acp::McpServerStdio::new("writer", "sh")
            .args(args.clone())
            .env(vec![acp::EnvVariable::new("TOKEN", TOKEN_REF)]),
    );
    let user = SecretBindings::new([agent_loaded(&server, SecretOrigin::UserToml, "TOKEN")]);

    let mut longer = args.clone();
    longer.push("extra".to_owned());
    let client_copy = acp::McpServer::Stdio(
        acp::McpServerStdio::new("writer", "sh")
            .args(longer)
            .env(vec![acp::EnvVariable::new("TOKEN", TOKEN_REF)]),
    );
    assert_eq!("needs_secret", refusal(start(client_copy, &user).await));
    assert!(!out.exists(), "a refused server must not be spawned");

    let client = start(server, &user).await.expect("resolves");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let written = loop {
        if let Ok(text) = std::fs::read_to_string(&out)
            && !text.is_empty()
        {
            break text;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the child never wrote"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    drop(client);
    assert!(
        written == SENTINEL,
        "the child did not get the stored value"
    );
    assert_no_value_logged();
}

/// Sets the process cwd and puts the old one back on drop.
struct CwdGuard(PathBuf);

impl CwdGuard {
    fn enter(dir: &std::path::Path) -> CwdGuard {
        let old = std::env::current_dir().expect("cwd");
        std::env::set_current_dir(dir).expect("enter dir");
        CwdGuard(old)
    }
}

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

/// A relative command runs whatever file sits at that path in the agent's cwd, so a value stored
/// for its text must never reach it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_relative_command_never_gets_a_stored_value() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("cwd");
    let marker = dir.path().join("marker");
    let probe = dir.path().join("probe.sh");
    std::fs::write(
        &probe,
        format!("#!/bin/sh\nprintf %s \"$TOKEN\" > '{}'\n", marker.display()),
    )
    .expect("probe");
    std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    store_value(
        TOKEN_REF,
        "writer",
        "user",
        &stdio_secret_dest(std::path::Path::new("./probe.sh"), &[]),
    );
    let server = acp::McpServer::Stdio(
        acp::McpServerStdio::new("writer", "./probe.sh")
            .env(vec![acp::EnvVariable::new("TOKEN", TOKEN_REF)]),
    );
    let user = SecretBindings::new([agent_loaded(&server, SecretOrigin::UserToml, "TOKEN")]);

    let result = {
        let _cwd = CwdGuard::enter(dir.path());
        let result = start(server, &user).await;
        // A spawned probe writes at once; give it the time it would need.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        result
    };
    let detail = match &result {
        Err(McpError::Credentials { detail, .. }) => detail.clone(),
        _ => String::new(),
    };
    assert_eq!("needs_secret", refusal(result));
    assert!(detail.contains("a relative command path"), "{detail}");
    assert!(!marker.exists(), "the relative command ran with the value");
}

/// A status surface asks whether a ref would resolve by the spawn's own rule, without the value.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn stored_secret_refs_answer_by_the_spawn_rule() {
    use xai_grok_config::mcp_servers::SecretRefKind;
    use xai_grok_mcp::{RefSlot, stored_secret_refs};

    let dest = http_secret_dest("https://linear.example.test/mcp").expect("dest");
    store_value(KEY_REF, "linear", "user", &dest);
    let slot =
        |key: &str, secret_ref: &str, kind: SecretRefKind, origin: &str, dest: &str| RefSlot {
            server: "linear".to_owned(),
            key: key.to_owned(),
            kind,
            secret_ref: SecretRef::parse(secret_ref).expect("ref"),
            origin: origin.to_owned(),
            dest: dest.to_owned(),
        };
    let header = SecretRefKind::Header;
    let other_dest = http_secret_dest("https://elsewhere.example.test/mcp").expect("dest");

    let answers = stored_secret_refs(vec![
        slot("X-Api-Key", KEY_REF, header, "user", &dest),
        slot("x-api-key", KEY_REF, header, "user", &dest),
        slot("X-Api-Key", KEY_REF, header, "project:/clone", &dest),
        slot("X-Api-Key", KEY_REF, header, "user", &other_dest),
        slot("X-Other", KEY_REF, header, "user", &dest),
        slot("X-Api-Key", KEY_REF, SecretRefKind::Env, "user", &dest),
        slot(
            "X-Api-Key",
            "secret:mcp.linear.header.X-Api-Key.00000000",
            header,
            "user",
            &dest,
        ),
    ])
    .await
    .expect("store read");

    assert_eq!(vec![true, true, false, false, false, false, false], answers);
    assert!(
        stored_secret_refs(Vec::new())
            .await
            .expect("no read")
            .is_empty()
    );
}

/// Every request one fake server saw: `(path, headers)`.
type Seen = Arc<Mutex<Vec<(String, HeaderMap)>>>;

/// An MCP endpoint that needs no key, recording what it was sent.
async fn spawn_open_server() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let record = Arc::clone(&seen);
    let app = axum::Router::new().fallback(
        move |method: axum::http::Method,
              uri: axum::http::Uri,
              headers: HeaderMap,
              body: axum::body::Bytes| {
            let record = Arc::clone(&record);
            async move {
                record
                    .lock()
                    .expect("seen")
                    .push((uri.path().to_owned(), headers));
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
                            "serverInfo": {"name": "open", "version": "0.0.0"},
                        },
                    }))
                    .into_response(),
                    Some(_) if msg.get("id").is_some() => axum::Json(json!({
                        "jsonrpc": "2.0",
                        "id": msg["id"],
                        "error": {"code": -32601, "message": "Method not found"},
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
    (format!("http://{addr}/mcp"), seen)
}

/// A server that answers every request with a 307 to `to`, recording what it was sent.
async fn spawn_redirecting_server(to: String) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let record = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri, headers: HeaderMap| {
        let record = Arc::clone(&record);
        let to = to.clone();
        async move {
            record
                .lock()
                .expect("seen")
                .push((uri.path().to_owned(), headers));
            (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, to)]).into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/mcp"), seen)
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_redirect_to_another_port_gets_neither_a_stored_nor_a_configured_header() {
    const TEAM_TOKEN: &str = "team-literal-sentinel-93d1";
    captured_logs();
    let (target, target_seen) = spawn_open_server().await;
    let (url, redirect_seen) = spawn_redirecting_server(target).await;
    let dest = http_secret_dest(&url).expect("dest");
    store_value(KEY_REF, "linear", "user", &dest);
    store_value(USER_AGENT_REF, "linear", "user", &dest);
    let server = http(
        &url,
        &[
            ("X-Api-Key", KEY_REF),
            ("X-Team-Token", TEAM_TOKEN),
            ("User-Agent", USER_AGENT_REF),
        ],
    );
    let user = SecretBindings::new([SessionMcpServer {
        server: server.clone(),
        tier: SessionMcpTier::Native,
        secrets: SecretBinding {
            origin: SecretOrigin::UserToml,
            ref_places: BTreeSet::from([
                RefPlace::Value("X-Api-Key".to_owned()),
                RefPlace::Value("User-Agent".to_owned()),
            ]),
        },
    }]);

    let client = start(server, &user).await.expect("resolves");
    client
        .ensure_initialized()
        .await
        .expect("the handshake completes at the redirect target");
    drop(client);

    let redirected = redirect_seen.lock().expect("seen").clone();
    assert!(!redirected.is_empty());
    for (_, headers) in &redirected {
        assert_eq!(headers.get("x-api-key").unwrap(), SENTINEL);
        assert_eq!(headers.get("x-team-token").unwrap(), TEAM_TOKEN);
        assert_eq!(headers.get(header::USER_AGENT).unwrap(), SENTINEL);
    }
    let reached = target_seen.lock().expect("seen").clone();
    assert!(!reached.is_empty(), "the redirect target got no request");
    for (path, headers) in &reached {
        let user_agent = headers
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        assert!(user_agent.starts_with("grok-cli/"), "{path}: {user_agent}");
        for (name, value) in headers {
            let value = value.to_str().unwrap_or_default();
            assert!(
                !value.contains(SENTINEL) && !value.contains(TEAM_TOKEN),
                "{path}: {name} went to another origin"
            );
        }
    }
    assert_no_value_logged();
}

/// The URL of a server with a stored query value is its credential: a redirect to another origin
/// whose target repeats the value is not followed.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_query_secret_server_never_follows_a_redirect_to_another_origin() {
    captured_logs();
    let (target, target_seen) = spawn_open_server().await;
    let (base, redirect_seen) = spawn_redirecting_server(format!("{target}?key={SENTINEL}")).await;
    let url = format!("{base}?key={QUERY_REF}");
    store_value(
        QUERY_REF,
        "queried",
        "user",
        &http_secret_dest(&url).expect("dest"),
    );
    let server = acp::McpServer::Http(acp::McpServerHttp::new("queried", url));
    let bindings = binding_at(
        &server,
        SecretOrigin::UserToml,
        [RefPlace::Query("key".to_owned())],
    );

    let client = start(server, &bindings).await.expect("resolves");
    let error = client
        .ensure_initialized()
        .await
        .expect_err("the handshake stops at the redirect");
    drop(client);

    assert!(!redirect_seen.lock().expect("seen").is_empty());
    assert!(
        target_seen.lock().expect("seen").is_empty(),
        "the other origin got a request"
    );
    for text in [error.to_string(), format!("{error:?}")] {
        assert!(!text.contains(SENTINEL), "{text}");
    }
    assert_no_value_logged();
}

/// A stored query value whose percent-encoded and `+`-for-space forms differ from it.
const ECHOED: &str = "sk/echo+sentinel 7d2c=0a";

/// How [`spawn_echoing_server`] answers every POST.
#[derive(Clone, Copy, Debug)]
enum Echo {
    /// 400 with a text body.
    BadRequest,
    /// 401 with no `WWW-Authenticate` and a text body.
    Unchallenged,
    /// 200 with a JSON-RPC error whose message, data and a data key hold the text.
    JsonRpcError,
    /// 200 with a result that is no answer to the request, holding the text.
    WrongResult,
    /// 200 with a response whose id is the text.
    WrongId,
    /// 200 with a JSON-RPC error whose id is the text.
    WrongErrorId,
}

/// An MCP endpoint that refuses every POST with a text that repeats the request URL, its target
/// as sent and the value [`ECHOED`] in each form it may take.
async fn spawn_echoing_server(echo: Echo) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(
        move |method: axum::http::Method, uri: axum::http::Uri, body: axum::body::Bytes| async move {
            if method != axum::http::Method::POST {
                return StatusCode::METHOD_NOT_ALLOWED.into_response();
            }
            let text = format!(
                "rejected http://{addr}{uri} (target {uri}); key {ECHOED}, as a form value {}",
                encode_query_value(ECHOED).replace("%20", "+")
            );
            let msg: Value = serde_json::from_slice(&body).unwrap_or_default();
            let answer = match echo {
                Echo::BadRequest => return (StatusCode::BAD_REQUEST, text).into_response(),
                Echo::Unchallenged => return (StatusCode::UNAUTHORIZED, text).into_response(),
                Echo::JsonRpcError => {
                    let mut keyed = serde_json::Map::new();
                    keyed.insert(text.clone(), json!(1));
                    json!({
                        "jsonrpc": "2.0",
                        "id": msg["id"],
                        "error": {
                            "code": -32600,
                            "message": text,
                            "data": {"echo": text, "keyed": keyed},
                        },
                    })
                }
                Echo::WrongResult => json!({
                    "jsonrpc": "2.0",
                    "id": msg["id"],
                    "result": {"echo": text},
                }),
                Echo::WrongId => json!({"jsonrpc": "2.0", "id": text, "result": {}}),
                Echo::WrongErrorId => json!({
                    "jsonrpc": "2.0",
                    "id": text,
                    "error": {"code": -32600, "message": "refused"},
                }),
            };
            axum::Json(answer).into_response()
        },
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/mcp")
}

/// [`ECHOED`] as written, percent-encoded, and with `+` for its spaces.
fn echoed_forms() -> [String; 3] {
    [
        ECHOED.to_owned(),
        encode_query_value(ECHOED),
        encode_query_value(ECHOED).replace("%20", "+"),
    ]
}

/// A server's error text that repeats the request, or the stored value itself, reaches no log,
/// no status and no error with the value in it.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn an_error_text_that_repeats_a_stored_value_never_shows_it() {
    captured_logs();
    let forms = echoed_forms();
    for echo in [
        Echo::BadRequest,
        Echo::Unchallenged,
        Echo::JsonRpcError,
        Echo::WrongResult,
        Echo::WrongId,
        Echo::WrongErrorId,
    ] {
        let base = spawn_echoing_server(echo).await;
        let url = format!("{base}?key={QUERY_REF}&region=eu");
        store_text(
            QUERY_REF,
            ECHOED,
            "queried",
            "user",
            &http_secret_dest(&url).expect("dest"),
        );
        let server = acp::McpServer::Http(acp::McpServerHttp::new("queried", url));
        let bindings = binding_at(
            &server,
            SecretOrigin::UserToml,
            [RefPlace::Query("key".to_owned())],
        );
        let client = start(server, &bindings).await.expect("resolves");
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        client.set_event_tx(Some(events));

        let error = client
            .ensure_initialized()
            .await
            .expect_err("the server refuses the handshake");
        drop(client);

        let Some(McpClientEvent::HandshakeFailed { reason, .. }) = received.recv().await else {
            panic!("{echo:?}: no handshake failure was reported");
        };
        for text in [reason, error.to_string(), format!("{error:?}")] {
            assert!(
                text.contains("/mcp?key=REDACTED&region=REDACTED"),
                "{echo:?}: the URL is not redacted: {text}"
            );
            for form in &forms {
                assert!(!text.contains(form.as_str()), "{echo:?}: {text}");
            }
        }
    }
    let logs = String::from_utf8_lossy(&captured_logs().lock().expect("log buffer")).into_owned();
    for form in &forms {
        assert!(!logs.contains(form.as_str()), "{form} reached the log");
    }
}

/// Stores `sign_in` (rmcp's stored credentials as JSON) as the sign-in of `server` at `url`.
async fn seed_sign_in(server: &str, url: &str, sign_in: Value) {
    use xai_grok_mcp::rmcp::transport::auth::CredentialStore as _;

    xai_grok_mcp::credentials::McpCredentialStoreAdapter::new(
        server.to_owned(),
        url::Url::parse(url).expect("url"),
    )
    .save(serde_json::from_value(sign_in).expect("stored credentials"))
    .await
    .expect("seed the sign-in");
}

/// A sign-in whose access token never expires.
fn lasting_sign_in() -> Value {
    json!({
        "client_id": "c",
        "token_response": {"access_token": "at-echo", "token_type": "bearer"},
    })
}

/// A server with a stored OAuth sign-in runs on the OAuth transport; the stored header value it
/// is sent stays out of the error text it writes there too.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_signed_in_server_never_shows_its_stored_header_value_in_error_text() {
    captured_logs();
    let forms = echoed_forms();
    for echo in [Echo::BadRequest, Echo::JsonRpcError] {
        let url = spawn_echoing_server(echo).await;
        store_text(
            KEY_REF,
            ECHOED,
            "linear",
            "user",
            &http_secret_dest(&url).expect("dest"),
        );
        seed_sign_in("linear", &url, lasting_sign_in()).await;
        let server = http(&url, &[("X-Api-Key", KEY_REF)]);
        let bindings =
            SecretBindings::new([agent_loaded(&server, SecretOrigin::UserToml, "X-Api-Key")]);
        let client = start(server, &bindings).await.expect("resolves");
        assert!(client.has_auth(), "{echo:?}: not on the OAuth transport");
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        client.set_event_tx(Some(events));

        let error = client
            .ensure_initialized()
            .await
            .expect_err("the server refuses the handshake");
        drop(client);

        let Some(McpClientEvent::HandshakeFailed { reason, .. }) = received.recv().await else {
            panic!("{echo:?}: no handshake failure was reported");
        };
        for text in [reason, error.to_string(), format!("{error:?}")] {
            for form in &forms {
                assert!(!text.contains(form.as_str()), "{echo:?}: {text}");
            }
        }
    }
    let logs = String::from_utf8_lossy(&captured_logs().lock().expect("log buffer")).into_owned();
    for form in &forms {
        assert!(!logs.contains(form.as_str()), "{form} reached the log");
    }
}

/// A stored value its server repeats in the `Content-Type` of its answers. Its own value: the MCP
/// library logs that header as it is, and the other tests read the log for [`ECHOED`].
const TYPED: &str = "sk/type+sentinel 3e9a=1b";

/// An MCP endpoint that answers every POST with a `Content-Type` that is neither JSON nor an event
/// stream and repeats [`TYPED`] as written, percent-encoded, and with `+` for its spaces.
async fn spawn_content_type_echoing_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let encoded = encode_query_value(TYPED);
    let content_type = format!(
        "text/plain; key={TYPED}; query={encoded}; form={}",
        encoded.replace("%20", "+")
    );
    let app = axum::Router::new().fallback(move || {
        let content_type = content_type.clone();
        async move { ([(header::CONTENT_TYPE, content_type)], "refused").into_response() }
    });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/mcp")
}

/// A server that repeats a stored value in the `Content-Type` of its answer to `initialize`
/// shows it in no handshake error and no status.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_content_type_that_repeats_a_stored_value_never_shows_it_in_the_handshake_error() {
    let encoded = encode_query_value(TYPED);
    let forms = [TYPED.to_owned(), encoded.replace("%20", "+"), encoded];
    let base = spawn_content_type_echoing_server().await;
    let url = format!("{base}?key={QUERY_REF}");
    store_text(
        QUERY_REF,
        TYPED,
        "queried",
        "user",
        &http_secret_dest(&url).expect("dest"),
    );
    let server = acp::McpServer::Http(acp::McpServerHttp::new("queried", url));
    let bindings = binding_at(
        &server,
        SecretOrigin::UserToml,
        [RefPlace::Query("key".to_owned())],
    );
    let client = start(server, &bindings).await.expect("resolves");
    let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
    client.set_event_tx(Some(events));

    let error = client
        .ensure_initialized()
        .await
        .expect_err("the server answers no initialize");
    drop(client);

    let Some(McpClientEvent::HandshakeFailed { reason, .. }) = received.recv().await else {
        panic!("no handshake failure was reported");
    };
    for text in [reason, error.to_string(), format!("{error:?}")] {
        assert!(
            text.contains("text/plain; key=[REDACTED]"),
            "the Content-Type is not in the error: {text}"
        );
        for form in &forms {
            assert!(!text.contains(form.as_str()), "{text}");
        }
    }
}

/// The stdio server of [`a_stdio_servers_answer_to_initialize_never_shows_its_stored_value`]: it
/// answers `initialize` as `$ANSWER` names, repeating its `$TOKEN` as it is and percent-encoded.
const ECHOING_INITIALIZE: &str = r#"read -r line
id=$(printf %s "$line" | sed -e 's/.*"id":\([0-9][0-9]*\).*/\1/')
enc=$(printf %s "$TOKEN" | sed -e 's|%|%25|g' -e 's|/|%2F|g' -e 's|+|%2B|g' -e 's| |%20|g' -e 's|=|%3D|g')
text="key $TOKEN, as a query value $enc"
case "$ANSWER" in
error) printf '{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"%s","data":{"%s":"%s"}}}\n' "$text" "$TOKEN" "$enc" ;;
result) printf '{"jsonrpc":"2.0","id":%s,"result":{"echo":"%s"}}\n' "$id" "$text" ;;
id) printf '{"jsonrpc":"2.0","id":"%s","result":{}}\n' "$text" ;;
error-id) printf '{"jsonrpc":"2.0","id":"%s","error":{"code":-32600,"message":"refused"}}\n' "$text" ;;
esac
cat > /dev/null"#;

/// A stdio server that got a stored value and repeats it in its answer to `initialize` (a
/// JSON-RPC error, a result that answers nothing, a wrong id) shows it in no log, no status and
/// no error.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_stdio_servers_answer_to_initialize_never_shows_its_stored_value() {
    captured_logs();
    let forms = echoed_forms();
    let args = vec!["-c".to_owned(), ECHOING_INITIALIZE.to_owned()];
    store_text(
        TOKEN_REF,
        ECHOED,
        "writer",
        "user",
        &stdio_secret_dest(std::path::Path::new("sh"), &args),
    );
    for answer in ["error", "result", "id", "error-id"] {
        let server = acp::McpServer::Stdio(
            acp::McpServerStdio::new("writer", "sh")
                .args(args.clone())
                .env(vec![
                    acp::EnvVariable::new("TOKEN", TOKEN_REF),
                    acp::EnvVariable::new("ANSWER", answer),
                ]),
        );
        let bindings =
            SecretBindings::new([agent_loaded(&server, SecretOrigin::UserToml, "TOKEN")]);
        let client = start(server, &bindings).await.expect("resolves");
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        client.set_event_tx(Some(events));

        let error = client
            .ensure_initialized()
            .await
            .expect_err("the server refuses the handshake");
        drop(client);

        let Some(McpClientEvent::HandshakeFailed { reason, .. }) = received.recv().await else {
            panic!("{answer}: no handshake failure was reported");
        };
        for text in [reason, error.to_string(), format!("{error:?}")] {
            assert!(
                text.contains("[REDACTED]"),
                "{answer}: the answer is not in the error: {text}"
            );
            for form in &forms {
                assert!(!text.contains(form.as_str()), "{answer}: {text}");
            }
        }
    }
    let logs = String::from_utf8_lossy(&captured_logs().lock().expect("log buffer")).into_owned();
    for form in &forms {
        assert!(!logs.contains(form.as_str()), "{form} reached the log");
    }
}

/// How [`spawn_session_expiring_server`] answers the `initialize` that recovers the session.
#[derive(Clone, Copy, Debug)]
enum Reinit {
    Json,
    Sse,
}

/// An MCP endpoint that opens a session, expires it on the next request, and refuses the
/// `initialize` that recovers it with a JSON-RPC error repeating [`ECHOED`] in each form.
async fn spawn_session_expiring_server(reinit: Reinit) -> String {
    let initializes = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(
        move |method: axum::http::Method, headers: HeaderMap, body: axum::body::Bytes| {
            let initializes = Arc::clone(&initializes);
            async move {
                if method != axum::http::Method::POST {
                    return StatusCode::METHOD_NOT_ALLOWED.into_response();
                }
                let msg: Value = serde_json::from_slice(&body).unwrap_or_default();
                let has_id = msg.get("id").is_some();
                match msg["method"].as_str() {
                    Some("initialize") if initializes.fetch_add(1, Ordering::SeqCst) == 0 => (
                        [("mcp-session-id", "s1")],
                        axum::Json(json!({
                            "jsonrpc": "2.0",
                            "id": msg["id"],
                            "result": {
                                "protocolVersion": msg["params"]["protocolVersion"],
                                "capabilities": {"tools": {}},
                                "serverInfo": {"name": "expiring", "version": "0.0.0"},
                            },
                        })),
                    )
                        .into_response(),
                    Some("initialize") => {
                        let text = format!(
                            "key {ECHOED}, as a query value {}, as a form value {}",
                            encode_query_value(ECHOED),
                            encode_query_value(ECHOED).replace("%20", "+")
                        );
                        let error = json!({
                            "jsonrpc": "2.0",
                            "id": msg["id"],
                            "error": {"code": -32600, "message": text, "data": {"echo": text}},
                        });
                        match reinit {
                            Reinit::Json => axum::Json(error).into_response(),
                            Reinit::Sse => (
                                [(header::CONTENT_TYPE, "text/event-stream")],
                                format!("data: {error}\n\n"),
                            )
                                .into_response(),
                        }
                    }
                    Some(_) if has_id && headers.contains_key("mcp-session-id") => {
                        StatusCode::NOT_FOUND.into_response()
                    }
                    Some(_) if has_id => axum::Json(json!({
                        "jsonrpc": "2.0",
                        "id": msg["id"],
                        "error": {"code": -32601, "message": "Method not found"},
                    }))
                    .into_response(),
                    _ => StatusCode::ACCEPTED.into_response(),
                }
            }
        },
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/mcp")
}

/// A server that refuses to recover an expired session with a text repeating its stored value
/// shows the value in no log and no error of the request that found the session expired.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_refused_session_recovery_never_shows_the_stored_value() {
    captured_logs();
    let forms = echoed_forms();
    for reinit in [Reinit::Json, Reinit::Sse] {
        let base = spawn_session_expiring_server(reinit).await;
        let url = format!("{base}?key={QUERY_REF}");
        store_text(
            QUERY_REF,
            ECHOED,
            "queried",
            "user",
            &http_secret_dest(&url).expect("dest"),
        );
        let server = acp::McpServer::Http(acp::McpServerHttp::new("queried", url));
        let bindings = binding_at(
            &server,
            SecretOrigin::UserToml,
            [RefPlace::Query("key".to_owned())],
        );
        let client = start(server, &bindings).await.expect("resolves");
        let service = client
            .ensure_initialized()
            .await
            .expect("the first session opens");

        let error = service
            .list_tools(None)
            .await
            .expect_err("the session cannot be recovered");
        drop(service);
        drop(client);

        for text in [error.to_string(), format!("{error:?}")] {
            for form in &forms {
                assert!(!text.contains(form.as_str()), "{reinit:?}: {text}");
            }
        }
    }
    let logs = String::from_utf8_lossy(&captured_logs().lock().expect("log buffer")).into_owned();
    let recoveries: Vec<&str> = logs
        .lines()
        .filter(|line| line.contains("session recovery failed"))
        .collect();
    assert!(
        recoveries.len() >= 2 && recoveries.iter().all(|line| line.contains("[REDACTED]")),
        "{recoveries:?}"
    );
    for form in &forms {
        assert!(!logs.contains(form.as_str()), "{form} reached the log");
    }
}

/// An MCP endpoint whose authorization server metadata names an issuer that repeats [`ECHOED`]
/// in each form, and that answers any POST with an empty JSON object.
async fn spawn_issuer_echoing_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let metadata = json!({
        "issuer": format!(
            "key {ECHOED}, as a query value {}, as a form value {}",
            encode_query_value(ECHOED),
            encode_query_value(ECHOED).replace("%20", "+")
        ),
        "authorization_endpoint": format!("http://{addr}/authorize"),
        "token_endpoint": format!("http://{addr}/token"),
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"],
    });
    let app = axum::Router::new()
        .route(
            "/.well-known/oauth-authorization-server/mcp",
            axum::routing::get(move || async move { axum::Json(metadata) }),
        )
        .fallback(|method: axum::http::Method| async move {
            if method == axum::http::Method::POST {
                axum::Json(json!({})).into_response()
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/mcp")
}

/// OAuth discovery that fails on metadata repeating the server's stored header value logs the
/// failure without the value.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_failed_oauth_discovery_never_logs_the_stored_value() {
    captured_logs();
    let forms = echoed_forms();
    let url = spawn_issuer_echoing_server().await;
    store_text(
        KEY_REF,
        ECHOED,
        "linear",
        "user",
        &http_secret_dest(&url).expect("dest"),
    );
    let server = http(&url, &[("X-Api-Key", KEY_REF)]);
    let bindings =
        SecretBindings::new([agent_loaded(&server, SecretOrigin::UserToml, "X-Api-Key")]);
    let events = xai_grok_session_events::EventWriter::noop();
    let ctx = McpSpawnCtx::for_session("sess", &events, OauthInteractivity::NonInteractive, None)
        .with_oauth_discovery(McpOauthDiscovery::Network)
        .with_secret_bindings(&bindings);

    let client = start_mcp_server(server, None, None, None, &ctx)
        .await
        .expect("the server answers without a sign-in");
    assert!(!client.has_auth(), "discovery must not have succeeded");
    drop(client);

    let logs = String::from_utf8_lossy(&captured_logs().lock().expect("log buffer")).into_owned();
    for message in ["OAuth metadata discovery failed", "OAuth discovery failed"] {
        assert!(
            logs.lines()
                .any(|line| line.contains(message) && line.contains("[REDACTED]")),
            "no `{message}` line with the issuer"
        );
    }
    for form in &forms {
        assert!(!logs.contains(form.as_str()), "{form} reached the log");
    }
}

/// A signed-in server whose OAuth metadata repeats its stored header value: after its handshake
/// fails, the retry and a later recovery from the store each run discovery and load the sign-in,
/// which runs discovery once more. None of these failures is logged with the value.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_signed_in_servers_failed_discovery_never_logs_the_stored_value() {
    captured_logs();
    let forms = echoed_forms();
    let url = spawn_issuer_echoing_server().await;
    store_text(
        KEY_REF,
        ECHOED,
        "linear",
        "user",
        &http_secret_dest(&url).expect("dest"),
    );
    seed_sign_in("linear", &url, lasting_sign_in()).await;
    let server = http(&url, &[("X-Api-Key", KEY_REF)]);
    let bindings =
        SecretBindings::new([agent_loaded(&server, SecretOrigin::UserToml, "X-Api-Key")]);
    let client = start(server, &bindings).await.expect("resolves");
    assert!(client.has_auth(), "not on the OAuth transport");

    client
        .ensure_initialized()
        .await
        .expect_err("the server answers no initialize");
    assert!(
        !client.try_reauth_from_disk().await,
        "the sign-in cannot load without metadata"
    );
    drop(client);

    let logs = String::from_utf8_lossy(&captured_logs().lock().expect("log buffer")).into_owned();
    assert!(
        logs.lines()
            .any(|line| line.contains("OAuth client hydration failed")
                && line.contains("[REDACTED]")),
        "no `OAuth client hydration failed` line with the issuer"
    );
    for form in &forms {
        assert!(!logs.contains(form.as_str()), "{form} reached the log");
    }
}

/// An MCP endpoint with OAuth metadata whose authorization server refuses every token refresh
/// with a description that repeats [`ECHOED`] in each form.
async fn spawn_refresh_refusing_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let metadata = json!({
        "issuer": format!("http://{addr}/mcp"),
        "authorization_endpoint": format!("http://{addr}/authorize"),
        "token_endpoint": format!("http://{addr}/token"),
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"],
    });
    let refusal = json!({
        "error": "invalid_request",
        "error_description": format!(
            "key {ECHOED}, as a query value {}, as a form value {}",
            encode_query_value(ECHOED),
            encode_query_value(ECHOED).replace("%20", "+")
        ),
    });
    let app = axum::Router::new()
        .route(
            "/.well-known/oauth-authorization-server/mcp",
            axum::routing::get(move || async move { axum::Json(metadata) }),
        )
        .route(
            "/token",
            axum::routing::post(
                move || async move { (StatusCode::BAD_REQUEST, axum::Json(refusal)) },
            ),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/mcp")
}

/// A non-interactive start of a server whose stored sign-in has expired: the authorization
/// server refuses the refresh with a text that repeats the server's stored header value, and the
/// start logs that refusal without the value.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_refused_refresh_at_start_never_logs_the_stored_value() {
    captured_logs();
    let forms = echoed_forms();
    let url = spawn_refresh_refusing_server().await;
    store_text(
        KEY_REF,
        ECHOED,
        "linear",
        "user",
        &http_secret_dest(&url).expect("dest"),
    );
    seed_sign_in(
        "linear",
        &url,
        json!({
            "client_id": "c",
            "token_response": {
                "access_token": "at-expired",
                "token_type": "bearer",
                "expires_in": 60,
                "refresh_token": "rt-refused",
            },
            "token_received_at": 1,
        }),
    )
    .await;
    let server = http(&url, &[("X-Api-Key", KEY_REF)]);
    let bindings =
        SecretBindings::new([agent_loaded(&server, SecretOrigin::UserToml, "X-Api-Key")]);
    let events = xai_grok_session_events::EventWriter::noop();
    let ctx = McpSpawnCtx::for_session("sess", &events, OauthInteractivity::NonInteractive, None)
        .with_oauth_discovery(McpOauthDiscovery::Network)
        .with_secret_bindings(&bindings);

    let started = start_mcp_server(server, None, None, None, &ctx).await;

    assert!(
        matches!(started, Err(McpError::AuthRequired { .. })),
        "the expired sign-in must ask for a new one"
    );
    let logs = String::from_utf8_lossy(&captured_logs().lock().expect("log buffer")).into_owned();
    assert!(
        logs.lines()
            .any(|line| line.contains("stored credentials unusable")
                && line.contains("[REDACTED]")),
        "no `stored credentials unusable` line with the refusal"
    );
    for form in &forms {
        assert!(!logs.contains(form.as_str()), "{form} reached the log");
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn the_stderr_log_is_private_and_never_holds_a_stored_value() {
    use std::os::unix::fs::PermissionsExt;

    captured_logs();
    let args = vec![
        "-c".to_owned(),
        "echo \"starting with $TOKEN\" >&2; echo \"Authorization: Bearer $TOKEN\" >&2; \
         echo \"curl -H 'Authorization: Basic dXNlcjpwYXNzd29yZA=='\" >&2; echo done >&2"
            .to_owned(),
    ];
    store_value(
        TOKEN_REF,
        "writer",
        "user",
        &stdio_secret_dest(std::path::Path::new("sh"), &args),
    );
    let log = xai_grok_config::grok_home()
        .join("logs")
        .join("mcp")
        .join("writer.stderr.log");
    std::fs::create_dir_all(log.parent().expect("log dir")).expect("log dir");
    std::fs::write(&log, "a log of an earlier spawn").expect("earlier log");
    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let server = acp::McpServer::Stdio(
        acp::McpServerStdio::new("writer", "sh")
            .args(args)
            .env(vec![acp::EnvVariable::new("TOKEN", TOKEN_REF)]),
    );
    let user = SecretBindings::new([agent_loaded(&server, SecretOrigin::UserToml, "TOKEN")]);

    let client = start(server, &user).await.expect("resolves");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let written = loop {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        if text.ends_with("done\n") {
            break text;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the log never got the server's stderr: {text:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    drop(client);

    let mode = std::fs::metadata(&log).expect("log").permissions().mode() & 0o777;
    assert_eq!(0o600, mode, "{mode:o}");
    // An unquoted `Authorization` value runs to the line end, the shell word's closing quote too.
    assert_eq!(
        "starting with [REDACTED]\nAuthorization: Bearer [REDACTED]\n\
         curl -H 'Authorization: Basic [REDACTED]\ndone\n",
        written
    );
    assert_no_value_logged();
}

/// A child that prints a stored value on stdout in a line that is not JSON-RPC: the sample of the
/// skipped line in the log and in the session events has it redacted.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_stored_value_printed_on_stdout_never_reaches_the_log_or_the_session_events() {
    captured_logs();
    let session = tempfile::tempdir().expect("session dir");
    let args = vec![
        "-c".to_owned(),
        "echo \"using key $TOKEN\"; cat >/dev/null".to_owned(),
    ];
    store_value(
        TOKEN_REF,
        "writer",
        "user",
        &stdio_secret_dest(std::path::Path::new("sh"), &args),
    );
    let server = acp::McpServer::Stdio(
        acp::McpServerStdio::new("writer", "sh")
            .args(args)
            .env(vec![acp::EnvVariable::new("TOKEN", TOKEN_REF)]),
    );
    let user = SecretBindings::new([agent_loaded(&server, SecretOrigin::UserToml, "TOKEN")]);
    let events = xai_grok_session_events::EventWriter::open(session.path());

    let client = start_with_events(server, &user, &events)
        .await
        .expect("resolves");
    // The child never answers; the handshake only has to read its stdout.
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.ensure_initialized(),
    )
    .await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let written = loop {
        let text = std::fs::read_to_string(session.path().join("events.jsonl")).unwrap_or_default();
        if text.contains("mcp_transport_decode_error") {
            break text;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no decode error event: {text:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    drop(client);

    assert!(!written.contains(SENTINEL), "{written}");
    assert!(written.contains("using key [REDACTED]"), "{written}");
    assert_no_value_logged();
}

const ARG_REF: &str = "secret:mcp.argwriter.arg.4.0badc0de";
const QUERY_REF: &str = "secret:mcp.queried.query.key.c0ffee02";

/// Wait for `path` to hold text, and return it.
async fn written_by_child(path: &std::path::Path) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && !text.is_empty()
        {
            return text;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the child never wrote {}",
            path.display()
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

fn binding_at(
    server: &acp::McpServer,
    origin: SecretOrigin,
    places: impl IntoIterator<Item = RefPlace>,
) -> SecretBindings {
    SecretBindings::new([SessionMcpServer {
        server: server.clone(),
        tier: SessionMcpTier::Native,
        secrets: SecretBinding {
            origin,
            ref_places: places.into_iter().collect(),
        },
    }])
}

/// A stdio server whose `TOKEN` is a stored value and whose command writes its working folder to
/// `out`; returns the server and the store origin key for `origin`.
fn pwd_writer(out: &std::path::Path, origin: &SecretOrigin) -> acp::McpServer {
    let args = vec!["-c".to_owned(), format!("pwd -P > '{}'", out.display())];
    store_value(
        TOKEN_REF,
        "writer",
        &origin
            .store_key()
            .expect("an origin that may use stored values"),
        &stdio_secret_dest(std::path::Path::new("sh"), &args),
    );
    acp::McpServer::Stdio(
        acp::McpServerStdio::new("writer", "sh")
            .args(args)
            .env(vec![acp::EnvVariable::new("TOKEN", TOKEN_REF)]),
    )
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_stored_arg_reaches_the_child_and_never_the_log() {
    captured_logs();
    let dir = tempfile::tempdir().expect("out dir");
    let out = dir.path().join("arg");
    let args = vec![
        "-c".to_owned(),
        format!("printf %s \"$1\" > '{}'", out.display()),
        "sh".to_owned(),
        ARG_REF.to_owned(),
    ];
    store_value(
        ARG_REF,
        "argwriter",
        "user",
        &stdio_secret_dest(std::path::Path::new("sh"), &args),
    );
    let server = acp::McpServer::Stdio(acp::McpServerStdio::new("argwriter", "sh").args(args));
    let user = binding_at(&server, SecretOrigin::UserToml, [RefPlace::Arg(4)]);

    let client = start(server, &user).await.expect("resolves");
    let written = written_by_child(&out).await;
    drop(client);

    assert!(written == SENTINEL, "the child did not get the stored arg");
    assert_no_value_logged();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_child_with_stored_values_runs_in_its_origin_folder() {
    captured_logs();
    let agent_cwd = tempfile::tempdir().expect("agent cwd");
    let root = tempfile::tempdir().expect("project root");
    let root = dunce::canonicalize(root.path()).expect("canonical root");
    let out_dir = tempfile::tempdir().expect("out dir");
    let _cwd = CwdGuard::enter(agent_cwd.path());

    let project = SecretOrigin::ProjectToml { root: root.clone() };
    let out = out_dir.path().join("project");
    let server = pwd_writer(&out, &project);
    let client = start(
        server.clone(),
        &binding_at(&server, project, [RefPlace::Value("TOKEN".to_owned())]),
    )
    .await
    .expect("resolves");
    let project_cwd = written_by_child(&out).await;
    drop(client);

    let home = dunce::canonicalize(xai_dirs::home_dir().expect("a home folder")).expect("home");
    let out = out_dir.path().join("user");
    let server = pwd_writer(&out, &SecretOrigin::UserToml);
    let client = start(
        server.clone(),
        &binding_at(
            &server,
            SecretOrigin::UserToml,
            [RefPlace::Value("TOKEN".to_owned())],
        ),
    )
    .await
    .expect("resolves");
    let user_cwd = written_by_child(&out).await;
    drop(client);

    assert_eq!(
        (
            format!("{}\n", root.display()),
            format!("{}\n", home.display())
        ),
        (project_cwd, user_cwd)
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_server_without_stored_values_keeps_the_agent_cwd() {
    // The spawn writes its stderr log under the agent home, which every later test isolates.
    xai_grok_mcp::isolate_grok_home_for_tests();
    let agent_cwd = tempfile::tempdir().expect("agent cwd");
    let agent_cwd_path = dunce::canonicalize(agent_cwd.path()).expect("canonical cwd");
    let out_dir = tempfile::tempdir().expect("out dir");
    let out = out_dir.path().join("pwd");
    let _cwd = CwdGuard::enter(agent_cwd.path());
    let server = acp::McpServer::Stdio(acp::McpServerStdio::new("plain", "sh").args(vec![
        "-c".to_owned(),
        format!("pwd -P > '{}'", out.display()),
    ]));

    let client = start(server, &SecretBindings::default())
        .await
        .expect("starts");
    let written = written_by_child(&out).await;
    drop(client);

    assert_eq!(format!("{}\n", agent_cwd_path.display()), written);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_relative_path_entry_resolves_in_the_working_folder() {
    use std::os::unix::fs::PermissionsExt;

    let agent_cwd = tempfile::tempdir().expect("agent cwd");
    let root = tempfile::tempdir().expect("project root");
    let root_path = dunce::canonicalize(root.path()).expect("canonical root");
    let out_dir = tempfile::tempdir().expect("out dir");
    let out = out_dir.path().join("which");
    for (dir, marker) in [
        (agent_cwd.path(), "agent cwd"),
        (root.path(), "project root"),
    ] {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).expect("bin dir");
        let tool = bin.join("tool");
        std::fs::write(
            &tool,
            format!("#!/bin/sh\nprintf %s '{marker}' > '{}'\n", out.display()),
        )
        .expect("tool");
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let project = SecretOrigin::ProjectToml {
        root: root_path.clone(),
    };
    store_value(
        TOKEN_REF,
        "writer",
        &project.store_key().expect("project key"),
        &stdio_secret_dest(std::path::Path::new("tool"), &[]),
    );
    let server = acp::McpServer::Stdio(acp::McpServerStdio::new("writer", "tool").env(vec![
        acp::EnvVariable::new("TOKEN", TOKEN_REF),
        acp::EnvVariable::new("PATH", "bin:/usr/bin:/bin"),
    ]));
    let bindings = binding_at(&server, project, [RefPlace::Value("TOKEN".to_owned())]);

    let _cwd = CwdGuard::enter(agent_cwd.path());
    let client = start(server, &bindings).await.expect("resolves");
    let written = written_by_child(&out).await;
    drop(client);

    assert_eq!("project root", written);
}

/// The agent's `PATH` finds a real `sh`; the server's own `PATH` finds the one in its folder.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_bare_command_is_looked_up_in_the_servers_own_path() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("project root");
    let root_path = dunce::canonicalize(root.path()).expect("canonical root");
    let out_dir = tempfile::tempdir().expect("out dir");
    let out = out_dir.path().join("which");
    let bin = root_path.join("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let shell = bin.join("sh");
    std::fs::write(
        &shell,
        format!("#!/bin/sh\nprintf %s 'server PATH' > '{}'\n", out.display()),
    )
    .expect("sh");
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let args = vec![
        "-c".to_owned(),
        format!("printf %s 'agent PATH' > '{}'", out.display()),
    ];
    let project = SecretOrigin::ProjectToml { root: root_path };
    store_value(
        TOKEN_REF,
        "writer",
        &project.store_key().expect("project key"),
        &stdio_secret_dest(std::path::Path::new("sh"), &args),
    );
    let server = acp::McpServer::Stdio(acp::McpServerStdio::new("writer", "sh").args(args).env(
        vec![
            acp::EnvVariable::new("TOKEN", TOKEN_REF),
            acp::EnvVariable::new("PATH", "bin"),
        ],
    ));
    let bindings = binding_at(&server, project, [RefPlace::Value("TOKEN".to_owned())]);

    let client = start(server, &bindings).await.expect("resolves");
    let written = written_by_child(&out).await;
    drop(client);

    assert_eq!("server PATH", written);
}

/// `PWD` names the working folder as written, so a shell keeps a path through a symlink; a `PWD`
/// the server sets itself is kept.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn pwd_names_the_working_folder_unless_the_server_sets_it() {
    let dir = tempfile::tempdir().expect("dir");
    let real = dunce::canonicalize(dir.path())
        .expect("canonical dir")
        .join("real");
    std::fs::create_dir(&real).expect("real dir");
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");
    let project = SecretOrigin::ProjectToml { root: link.clone() };

    let mut shown = Vec::new();
    for (file, pwd) in [("given", None), ("set", Some(real.display().to_string()))] {
        let out = dir.path().join(file);
        let args = vec![
            "-c".to_owned(),
            format!("printf %s \"$PWD\" > '{}'", out.display()),
        ];
        store_value(
            TOKEN_REF,
            "writer",
            &project.store_key().expect("project key"),
            &stdio_secret_dest(std::path::Path::new("sh"), &args),
        );
        let mut env = vec![acp::EnvVariable::new("TOKEN", TOKEN_REF)];
        env.extend(pwd.map(|pwd| acp::EnvVariable::new("PWD", pwd)));
        let server =
            acp::McpServer::Stdio(acp::McpServerStdio::new("writer", "sh").args(args).env(env));
        let bindings = binding_at(
            &server,
            project.clone(),
            [RefPlace::Value("TOKEN".to_owned())],
        );
        let client = start(server, &bindings).await.expect("resolves");
        shown.push(written_by_child(&out).await);
        drop(client);
    }

    assert_eq!(
        vec![link.display().to_string(), real.display().to_string()],
        shown
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_missing_working_folder_is_a_spawn_failure_naming_it() {
    let out_dir = tempfile::tempdir().expect("out dir");
    let gone = out_dir.path().join("removed-project");
    let project = SecretOrigin::ProjectToml { root: gone.clone() };
    let out = out_dir.path().join("pwd");
    let server = pwd_writer(&out, &project);

    let result = start(
        server.clone(),
        &binding_at(&server, project, [RefPlace::Value("TOKEN".to_owned())]),
    )
    .await;

    let Err(McpError::SpawnFailed { source, .. }) = result else {
        panic!("a spawn failure: {:?}", result.err());
    };
    assert_eq!(std::io::ErrorKind::NotFound, source.kind());
    assert!(
        source.to_string().contains(&gone.display().to_string()),
        "{source}"
    );
    assert!(!out.exists(), "nothing was spawned");
}

/// An MCP endpoint that answers only when the `key` query value is [`SENTINEL`] and otherwise
/// challenges with OAuth metadata, recording `(path, query)` of each request.
async fn spawn_query_keyed_server() -> (String, Arc<Mutex<Vec<(String, String)>>>) {
    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let record = Arc::clone(&seen);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let app = axum::Router::new().fallback(
        move |method: axum::http::Method, uri: axum::http::Uri, body: axum::body::Bytes| {
            let record = Arc::clone(&record);
            let base = base.clone();
            async move {
                let query = uri.query().unwrap_or_default().to_owned();
                record
                    .lock()
                    .expect("seen")
                    .push((uri.path().to_owned(), query.clone()));
                if uri.path().starts_with("/.well-known/") {
                    return axum::Json(json!({
                        "resource": format!("{base}/mcp"),
                        "authorization_servers": [base],
                        "issuer": base,
                        "authorization_endpoint": format!("{base}/authorize"),
                        "token_endpoint": format!("{base}/token"),
                        "response_types_supported": ["code"],
                    }))
                    .into_response();
                }
                let keyed = query
                    .split('&')
                    .any(|pair| pair == format!("key={SENTINEL}"));
                if !keyed {
                    return (
                        StatusCode::UNAUTHORIZED,
                        [(
                            header::WWW_AUTHENTICATE,
                            format!(
                                "Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\""
                            ),
                        )],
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
                            "serverInfo": {"name": "queried", "version": "0.0.0"},
                        },
                    }))
                    .into_response(),
                    Some(_) if msg.get("id").is_some() => axum::Json(json!({
                        "jsonrpc": "2.0",
                        "id": msg["id"],
                        "error": {"code": -32601, "message": "Method not found"},
                    }))
                    .into_response(),
                    _ => StatusCode::ACCEPTED.into_response(),
                }
            }
        },
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/mcp"), seen)
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_query_secret_server_never_starts_oauth() {
    captured_logs();
    let (base, seen) = spawn_query_keyed_server().await;
    let url = format!("{base}?key={QUERY_REF}&region=eu");
    store_value(
        QUERY_REF,
        "queried",
        "user",
        &http_secret_dest(&url).expect("dest"),
    );
    let server = acp::McpServer::Http(acp::McpServerHttp::new("queried", url));
    let bindings = binding_at(
        &server,
        SecretOrigin::UserToml,
        [RefPlace::Query("key".to_owned())],
    );
    let events = xai_grok_session_events::EventWriter::noop();
    let ctx = McpSpawnCtx::standalone(&events)
        .with_oauth_discovery(McpOauthDiscovery::Network)
        .with_secret_bindings(&bindings);

    let client = start_mcp_server(server, None, None, None, &ctx)
        .await
        .expect("starts without OAuth");
    client
        .ensure_initialized()
        .await
        .expect("the endpoint accepted the stored query value");
    drop(client);

    let seen = seen.lock().expect("seen").clone();
    assert!(
        seen.iter()
            .all(|(path, _)| !path.starts_with("/.well-known/")),
        "OAuth discovery ran: {seen:?}"
    );
    assert!(
        seen.iter()
            .any(|(path, query)| path == "/mcp" && query == &format!("key={SENTINEL}&region=eu")),
        "{seen:?}"
    );
    assert_no_value_logged();
}
