use std::sync::Arc;

use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::IntoResponse;
use futures::StreamExt;
use parking_lot::Mutex;
use serde_json::json;

use super::*;

const API_KEY: &str = "sk-redirect-sentinel-0f3c9a71";
const CONFIGURED_AUTH: &str = "Bearer configured-redirect-sentinel";
const OAUTH_TOKEN: &str = "oauth-redirect-sentinel";
/// A `User-Agent` from config or the credential store: it stays on the configured origin.
const CONFIGURED_USER_AGENT: &str = "ua-configured-sentinel";
const DEFAULT_USER_AGENT: &str = "grok-cli/default";

/// What one fake server saw: `(method, path, headers)` per request.
type Seen = Arc<Mutex<Vec<(Method, String, HeaderMap)>>>;

/// A server whose `/mcp` answers like an MCP endpoint, `/same` redirects to its own `/mcp`, and
/// `/hop` redirects with `status` to `hop_to`.
async fn spawn_server(hop_to: Option<String>, status: StatusCode) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let record = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
        let record = Arc::clone(&record);
        let hop_to = hop_to.clone();
        async move {
            record
                .lock()
                .push((method.clone(), uri.path().to_owned(), headers));
            match (uri.path(), &method) {
                ("/hop", _) => {
                    let to = hop_to.expect("a hop target");
                    (status, [(header::LOCATION, to)]).into_response()
                }
                ("/same", _) => {
                    (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, "/mcp")]).into_response()
                }
                ("/mcp", &Method::POST) => axum::Json(json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {},
                }))
                .into_response(),
                ("/mcp", &Method::GET) => (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    "data: {}\n\n",
                )
                    .into_response(),
                ("/mcp", &Method::DELETE) => StatusCode::OK.into_response(),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), seen)
}

/// `a` redirects `/hop` to `b`'s `/mcp`, on another port.
async fn pair(status: StatusCode) -> (String, Seen, Seen) {
    let (b, b_seen) = spawn_server(None, status).await;
    let (a, a_seen) = spawn_server(Some(format!("{b}/mcp")), status).await;
    (a, a_seen, b_seen)
}

fn client(mode: RedirectMode) -> OriginBoundClient {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("x-api-key", API_KEY.parse().unwrap());
    headers.insert(header::AUTHORIZATION, CONFIGURED_AUTH.parse().unwrap());
    headers.insert(header::USER_AGENT, CONFIGURED_USER_AGENT.parse().unwrap());
    OriginBoundClient::build(
        headers,
        HeaderValue::from_static(DEFAULT_USER_AGENT),
        mode,
        |builder| builder,
    )
    .expect("client builds")
}

fn ping() -> ClientJsonRpcMessage {
    serde_json::from_value(json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).expect("ping")
}

async fn post(client: &OriginBoundClient, url: String) -> StreamableHttpPostResponse {
    client
        .post_message(
            Arc::from(url),
            ping(),
            Some(Arc::from("session-1")),
            Some(OAUTH_TOKEN.to_owned()),
            HashMap::new(),
        )
        .await
        .expect("the call succeeds")
}

fn assert_carries_no_credential(seen: &Seen) {
    let seen = seen.lock();
    assert!(!seen.is_empty(), "the other origin got no request");
    for (method, path, headers) in seen.iter() {
        assert!(
            headers.get("x-api-key").is_none() && headers.get(header::AUTHORIZATION).is_none(),
            "{method} {path} carried a credential: {headers:?}"
        );
        assert_eq!(
            headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok()),
            Some(DEFAULT_USER_AGENT),
            "{method} {path}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_redirect_to_another_port_reaches_it_without_the_configured_headers() {
    for status in [
        StatusCode::TEMPORARY_REDIRECT,
        StatusCode::PERMANENT_REDIRECT,
    ] {
        let (a, a_seen, b_seen) = pair(status).await;
        let client = client(RedirectMode::Follow);

        let response = post(&client, format!("{a}/hop")).await;
        assert!(
            matches!(response, StreamableHttpPostResponse::Json(..)),
            "{status}"
        );
        assert_carries_no_credential(&b_seen);
        let b_requests = b_seen.lock().clone();
        assert_eq!(b_requests.len(), 1, "{status}");
        assert_eq!(b_requests[0].0, Method::POST, "the call keeps its method");
        assert_eq!(
            b_requests[0].2.get("mcp-session-id"),
            Some(&HeaderValue::from_static("session-1"))
        );

        let a_requests = a_seen.lock().clone();
        assert_eq!(a_requests.len(), 1);
        let headers = &a_requests[0].2;
        assert_eq!(headers.get("x-api-key").unwrap(), API_KEY);
        assert_eq!(
            headers.get(header::AUTHORIZATION).unwrap(),
            &format!("Bearer {OAUTH_TOKEN}")
        );
    }
}

/// A 301, 302 or 303 turns a POST into a GET without its body; the call is not sent again.
#[tokio::test(flavor = "multi_thread")]
async fn a_post_redirected_off_origin_by_301_302_or_303_is_not_sent_again() {
    for status in [
        StatusCode::MOVED_PERMANENTLY,
        StatusCode::FOUND,
        StatusCode::SEE_OTHER,
    ] {
        let (a, a_seen, b_seen) = pair(status).await;
        let client = client(RedirectMode::Follow);

        let result = client
            .post_message(
                Arc::from(format!("{a}/hop")),
                ping(),
                Some(Arc::from("session-1")),
                Some(OAUTH_TOKEN.to_owned()),
                HashMap::new(),
            )
            .await;

        assert!(result.is_err(), "{status}");
        assert!(
            b_seen.lock().is_empty(),
            "{status}: the other origin got a request"
        );
        assert_eq!(a_seen.lock().len(), 1, "{status}");
    }
}

/// A 301/302/303 on the configured origin turns the POST into a GET without its body; a 307 that
/// then leaves the origin keeps that GET, so the POST is not sent again there.
#[tokio::test(flavor = "multi_thread")]
async fn a_post_that_left_its_origin_after_a_hop_on_it_is_not_sent_again() {
    for first in [
        StatusCode::MOVED_PERMANENTLY,
        StatusCode::FOUND,
        StatusCode::SEE_OTHER,
    ] {
        let (b, b_seen) = spawn_server(None, StatusCode::OK).await;
        let to_b = format!("{b}/mcp");
        // `/first` redirects with `first` to `/hop` on its own origin; `/hop` leaves with a 307.
        let app = axum::Router::new().fallback(move |uri: Uri| {
            let to_b = to_b.clone();
            async move {
                if uri.path() == "/first" {
                    (first, [(header::LOCATION, "/hop".to_owned())]).into_response()
                } else {
                    (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, to_b)]).into_response()
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let result = client(RedirectMode::Follow)
            .post_message(
                Arc::from(format!("http://{a}/first")),
                ping(),
                Some(Arc::from("session-1")),
                Some(OAUTH_TOKEN.to_owned()),
                HashMap::new(),
            )
            .await;

        assert!(result.is_err(), "{first}");
        assert!(
            b_seen
                .lock()
                .iter()
                .all(|(method, ..)| *method != Method::POST),
            "{first}: the other origin got the POST"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_and_a_session_delete_follow_the_same_rule() {
    let (a, _, b_seen) = pair(StatusCode::TEMPORARY_REDIRECT).await;
    let client = client(RedirectMode::Follow);

    let mut stream = client
        .get_stream(
            Arc::from(format!("{a}/hop")),
            Some(Arc::from("session-1")),
            None,
            Some(OAUTH_TOKEN.to_owned()),
            HashMap::new(),
        )
        .await
        .expect("the stream opens");
    assert!(stream.next().await.is_some());
    client
        .delete_session(
            Arc::from(format!("{a}/hop")),
            Arc::from("session-1"),
            Some(OAUTH_TOKEN.to_owned()),
            HashMap::new(),
        )
        .await
        .expect("the delete succeeds");

    assert_carries_no_credential(&b_seen);
    let methods: Vec<Method> = b_seen.lock().iter().map(|(m, ..)| m.clone()).collect();
    assert_eq!(methods, vec![Method::GET, Method::DELETE]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_same_origin_redirect_keeps_the_configured_headers() {
    for mode in [RedirectMode::Follow, RedirectMode::SameOrigin] {
        let (a, a_seen, b_seen) = pair(StatusCode::TEMPORARY_REDIRECT).await;
        let client = client(mode);

        post(&client, format!("{a}/same")).await;

        let a_requests = a_seen.lock().clone();
        let paths: Vec<&str> = a_requests.iter().map(|(_, p, _)| p.as_str()).collect();
        assert_eq!(paths, vec!["/same", "/mcp"], "{mode:?}");
        for (_, _, headers) in &a_requests {
            assert_eq!(headers.get("x-api-key").unwrap(), API_KEY, "{mode:?}");
        }
        assert!(b_seen.lock().is_empty(), "{mode:?}");
    }
}

/// A URL that holds a stored value stays on its origin: a redirect elsewhere whose target repeats
/// the value is sent nowhere, a POST that keeps its body (307, 308) and a GET or DELETE alike.
#[tokio::test(flavor = "multi_thread")]
async fn a_same_origin_client_never_reaches_another_origin() {
    const QUERY_KEY: &str = "sk-same-origin-sentinel-2e61b0c4";
    for status in [
        StatusCode::FOUND,
        StatusCode::TEMPORARY_REDIRECT,
        StatusCode::PERMANENT_REDIRECT,
    ] {
        let (b, b_seen) = spawn_server(None, StatusCode::OK).await;
        let (a, a_seen) = spawn_server(Some(format!("{b}/mcp?key={QUERY_KEY}")), status).await;
        let client = client(RedirectMode::SameOrigin);
        let hop = format!("{a}/hop?key={QUERY_KEY}");

        let post = client
            .post_message(
                Arc::from(hop.clone()),
                ping(),
                Some(Arc::from("session-1")),
                Some(OAUTH_TOKEN.to_owned()),
                HashMap::new(),
            )
            .await
            .expect_err("the redirect leaves the origin");
        let stream = client
            .get_stream(
                Arc::from(hop.clone()),
                Some(Arc::from("session-1")),
                None,
                Some(OAUTH_TOKEN.to_owned()),
                HashMap::new(),
            )
            .await
            .err()
            .expect("the redirect leaves the origin");
        let delete = client
            .delete_session(
                Arc::from(hop),
                Arc::from("session-1"),
                Some(OAUTH_TOKEN.to_owned()),
                HashMap::new(),
            )
            .await
            .expect_err("the redirect leaves the origin");

        assert!(
            b_seen.lock().is_empty(),
            "{status}: the other origin got a request"
        );
        assert_eq!(3, a_seen.lock().len(), "{status}");
        for error in [post, stream, delete] {
            for text in [error.to_string(), format!("{error:?}")] {
                assert!(!text.contains(QUERY_KEY), "{status}: {text}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_follows_no_redirect_never_reaches_the_other_origin() {
    let (a, _, b_seen) = pair(StatusCode::TEMPORARY_REDIRECT).await;
    let client = client(RedirectMode::Never);

    let result = client
        .post_message(
            Arc::from(format!("{a}/hop")),
            ping(),
            None,
            None,
            HashMap::new(),
        )
        .await;

    assert!(result.is_err(), "a 307 is not an MCP answer");
    assert!(b_seen.lock().is_empty());
}

#[test]
fn an_origin_is_scheme_host_and_port() {
    let url = |s: &str| Url::parse(s).unwrap();
    assert!(same_origin(
        &url("https://mcp.example.com/a"),
        &url("https://mcp.example.com:443/b?x=1")
    ));
    for other in [
        "http://mcp.example.com/a",
        "https://mcp.example.com:8443/a",
        "https://evil.example.com/a",
        "https://example.com/a",
    ] {
        assert!(
            !same_origin(&url("https://mcp.example.com/a"), &url(other)),
            "{other}"
        );
    }
}

/// A port nothing listens on: bound and dropped at once.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.local_addr().expect("addr").port()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_request_names_its_url_without_query_values() {
    const QUERY_KEY: &str = "sk-query-sentinel-4d2e8f10";
    let url = format!("http://127.0.0.1:{}/mcp?key={QUERY_KEY}&n", closed_port());
    let client = client(RedirectMode::Follow);

    let post = client
        .post_message(Arc::from(url.clone()), ping(), None, None, HashMap::new())
        .await
        .expect_err("nothing listens");
    let stream = client
        .get_stream(Arc::from(url.clone()), None, None, None, HashMap::new())
        .await
        .err()
        .expect("nothing listens");
    let delete = client
        .delete_session(Arc::from(url), Arc::from("session-1"), None, HashMap::new())
        .await
        .expect_err("nothing listens");

    for error in [post, stream, delete] {
        let StreamableHttpError::Client(inner) = &error else {
            panic!("a client error: {error}");
        };
        let shown = inner.url().map(Url::as_str).unwrap_or_default().to_owned();
        assert!(shown.ends_with("/mcp?key=REDACTED&n"), "{shown}");
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains(QUERY_KEY), "{text}");
        }
    }
}

/// A server may echo the configured URL into its redirect target; the error that stops a POST at
/// the other origin never shows that target's query values.
#[tokio::test(flavor = "multi_thread")]
async fn a_redirect_off_origin_never_shows_the_targets_query_values() {
    const QUERY_KEY: &str = "sk-hop-sentinel-71c0e2aa";
    let (b, b_seen) = spawn_server(None, StatusCode::OK).await;
    let (a, _) = spawn_server(Some(format!("{b}/mcp?key={QUERY_KEY}")), StatusCode::FOUND).await;

    let error = client(RedirectMode::Follow)
        .post_message(
            Arc::from(format!("{a}/hop")),
            ping(),
            None,
            None,
            HashMap::new(),
        )
        .await
        .expect_err("a POST turned into a GET is not sent again");

    assert!(b_seen.lock().is_empty());
    for text in [error.to_string(), format!("{error:?}")] {
        assert!(!text.contains(QUERY_KEY), "{text}");
    }
}
