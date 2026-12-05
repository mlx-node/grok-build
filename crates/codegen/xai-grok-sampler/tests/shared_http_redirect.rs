//! The shared sampling clients follow a redirect only within the origin of the first request: an
//! `x-api-key` or an extra header never reaches another origin.

mod support;

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header::LOCATION};
use axum::response::IntoResponse;
use axum::routing::post;
use support::{pin_env, send_one};
use xai_grok_sampler::{AuthScheme, SamplerConfig, SamplingClient};

const KEY: &str = "sk-redirect-SENTINEL";
const EXTRA: &str = "x-tenant-secret";

/// The headers of every request a server got, in order.
type Seen = Arc<Mutex<Vec<HeaderMap>>>;

/// A server that answers `/v1/chat/completions` with a 307 to `location` and records the
/// headers of everything it gets.
async fn spawn(
    location: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
) -> (String, Seen) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let recorded = Arc::clone(&seen);
    let redirect_to = Arc::new(location);
    let app = Router::new().fallback(post(move |uri: axum::http::Uri, headers: HeaderMap| {
        let recorded = Arc::clone(&recorded);
        let redirect_to = Arc::clone(&redirect_to);
        async move {
            recorded.lock().unwrap().push(headers);
            match redirect_to(uri.path()) {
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
    (origin, seen)
}

fn config(origin: &str) -> SamplerConfig {
    SamplerConfig {
        api_key: Some(KEY.to_owned()),
        auth_scheme: AuthScheme::XApiKey,
        base_url: format!("{origin}/v1"),
        model: "test-model".to_owned(),
        extra_headers: [(EXTRA.to_owned(), "tenant-SENTINEL".to_owned())]
            .into_iter()
            .collect(),
        ..SamplerConfig::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_redirect_to_another_origin_is_not_followed() {
    pin_env();
    let (other, other_seen) = spawn(|_| None).await;
    let target = format!("{other}/v1/chat/completions");
    let (first, first_seen) = spawn(move |_| Some(target.clone())).await;

    send_one(&SamplingClient::new(config(&first)).unwrap()).await;

    assert_eq!(
        1,
        first_seen.lock().unwrap().len(),
        "the first origin got the request"
    );
    let other_seen = other_seen.lock().unwrap();
    assert!(
        other_seen.is_empty(),
        "another origin got {} request(s); x-api-key: {:?}",
        other_seen.len(),
        other_seen.first().map(|headers| headers.get("x-api-key"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_same_origin_redirect_is_followed_with_its_headers() {
    pin_env();
    let (first, seen) = spawn(|path| {
        (path == "/v1/chat/completions").then(|| "/v1/moved/chat/completions".to_owned())
    })
    .await;

    send_one(&SamplingClient::new(config(&first)).unwrap()).await;

    let seen = seen.lock().unwrap();
    assert_eq!(2, seen.len(), "the redirect is followed on the same origin");
    let moved = seen.get(1).expect("the moved request");
    assert_eq!(
        Some(KEY),
        moved.get("x-api-key").and_then(|v| v.to_str().ok())
    );
    assert_eq!(
        Some("tenant-SENTINEL"),
        moved.get(EXTRA).and_then(|v| v.to_str().ok())
    );
}
