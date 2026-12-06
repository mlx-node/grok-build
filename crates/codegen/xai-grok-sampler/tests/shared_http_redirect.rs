//! The shared sampling clients follow a redirect only within the origin of the first request: an
//! `x-api-key` or an extra header never reaches another origin.

mod support;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header::LOCATION};
use axum::response::IntoResponse;
use axum::routing::post;
use support::pin_env;
use xai_grok_sampler::{AuthScheme, SamplerConfig, SamplingClient};
use xai_grok_sampling_types::{
    ContentPart, ConversationItem, ConversationRequest, SamplingError, UserItem,
};

const KEY: &str = "sk-redirect-SENTINEL";
const EXTRA: &str = "x-tenant-secret";

/// `force_http1` of the shared HTTP/2 client and of the shared HTTP/1.1 client.
const SHARED_CLIENTS: [bool; 2] = [false, true];

/// The headers of every request a server got, in order.
type Seen = Arc<Mutex<Vec<HeaderMap>>>;

/// A server that answers a request with a 307 to `location(own address, path)`, or with `{}`
/// when that is `None`, and records the headers of everything it gets.
async fn spawn(
    location: impl Fn(SocketAddr, &str) -> Option<String> + Send + Sync + 'static,
) -> (String, Seen) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: Seen = Arc::default();
    let recorded = Arc::clone(&seen);
    let redirect_to = Arc::new(location);
    let app = Router::new().fallback(post(move |uri: axum::http::Uri, headers: HeaderMap| {
        let recorded = Arc::clone(&recorded);
        let redirect_to = Arc::clone(&redirect_to);
        async move {
            recorded.lock().unwrap().push(headers);
            match redirect_to(addr, uri.path()) {
                Some(target) => {
                    (StatusCode::TEMPORARY_REDIRECT, [(LOCATION, target)]).into_response()
                }
                None => (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    "{}",
                )
                    .into_response(),
            }
        }
    }));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), seen)
}

fn client(origin: &str, force_http1: bool) -> SamplingClient {
    SamplingClient::new(SamplerConfig {
        api_key: Some(KEY.to_owned()),
        auth_scheme: AuthScheme::XApiKey,
        base_url: format!("{origin}/v1"),
        model: "test-model".to_owned(),
        extra_headers: [(EXTRA.to_owned(), "tenant-SENTINEL".to_owned())]
            .into_iter()
            .collect(),
        force_http1,
        ..SamplerConfig::default()
    })
    .unwrap()
}

/// One chat request; a reply that is not an error is dropped.
async fn send(client: &SamplingClient) -> Result<(), SamplingError> {
    let request = ConversationRequest {
        items: vec![ConversationItem::User(UserItem {
            content: vec![ContentPart::Text {
                text: Arc::<str>::from("hi"),
            }],
            ..Default::default()
        })],
        ..Default::default()
    };
    client.conversation(request).await.map(drop)
}

/// The caller gets the 307 itself: the redirect was not followed.
fn assert_the_redirect_is_the_reply(sent: Result<(), SamplingError>, case: &str) {
    match sent {
        Err(SamplingError::Api { status, .. }) => {
            assert_eq!(307, status.as_u16(), "{case}");
        }
        other => panic!("{case}: expected the 307 as the reply, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_redirect_to_another_origin_is_not_followed() {
    pin_env();
    for force_http1 in SHARED_CLIENTS {
        let (other, other_seen) = spawn(|_, _| None).await;
        let target = format!("{other}/v1/chat/completions");
        let (first, first_seen) = spawn(move |_, _| Some(target.clone())).await;

        let sent = send(&client(&first, force_http1)).await;

        let case = format!("force_http1={force_http1}");
        assert_the_redirect_is_the_reply(sent, &case);
        assert_eq!(1, first_seen.lock().unwrap().len(), "{case}");
        let other_seen = other_seen.lock().unwrap();
        assert!(
            other_seen.is_empty(),
            "{case}: another origin got {} request(s); x-api-key: {:?}",
            other_seen.len(),
            other_seen.first().map(|headers| headers.get("x-api-key"))
        );
    }
}

/// `localhost` and `127.0.0.1` reach the same server on the same port, but they are two hosts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_redirect_to_another_host_on_the_same_port_is_not_followed() {
    pin_env();
    let (first, seen) = spawn(|addr, path| {
        (path == "/v1/chat/completions")
            .then(|| format!("http://localhost:{}/v1/moved/chat/completions", addr.port()))
    })
    .await;

    let sent = send(&client(&first, false)).await;

    assert_the_redirect_is_the_reply(sent, "localhost");
    assert_eq!(1, seen.lock().unwrap().len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_redirect_to_another_scheme_on_the_same_host_and_port_is_not_followed() {
    pin_env();
    let (first, seen) = spawn(|addr, path| {
        (path == "/v1/chat/completions")
            .then(|| format!("https://{addr}/v1/moved/chat/completions"))
    })
    .await;

    let sent = send(&client(&first, false)).await;

    assert_the_redirect_is_the_reply(sent, "https");
    assert_eq!(1, seen.lock().unwrap().len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_same_origin_redirect_is_followed_with_its_headers() {
    pin_env();
    for force_http1 in SHARED_CLIENTS {
        let (first, seen) = spawn(|_, path| {
            (path == "/v1/chat/completions").then(|| "/v1/moved/chat/completions".to_owned())
        })
        .await;

        let _reply = send(&client(&first, force_http1)).await;

        let case = format!("force_http1={force_http1}");
        let seen = seen.lock().unwrap();
        assert_eq!(
            2,
            seen.len(),
            "{case}: the redirect is followed on the same origin"
        );
        let moved = seen.get(1).expect("the moved request");
        assert_eq!(
            Some(KEY),
            moved.get("x-api-key").and_then(|v| v.to_str().ok()),
            "{case}"
        );
        assert_eq!(
            Some("tenant-SENTINEL"),
            moved.get(EXTRA).and_then(|v| v.to_str().ok()),
            "{case}"
        );
    }
}

/// Ten hops on one origin are followed; the eleventh redirect fails the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_same_origin_redirect_chain_stops_after_ten_hops() {
    pin_env();
    let (first, seen) = spawn(|_, path| {
        let hop = match path.strip_prefix("/v1/hop/") {
            Some(n) => n.parse::<u32>().unwrap(),
            None => 0,
        };
        (hop < 20).then(|| format!("/v1/hop/{}", hop + 1))
    })
    .await;

    let sent = send(&client(&first, false)).await;

    assert!(
        matches!(sent, Err(SamplingError::Http(_))),
        "too many redirects is a transport error: {sent:?}"
    );
    assert_eq!(
        11,
        seen.lock().unwrap().len(),
        "the first request and ten hops"
    );
}
