use async_trait::async_trait;
use reqwest::header::HeaderMap;
use reqwest_middleware::{ClientBuilder, ClientWithMiddleware, Middleware};
use tracing::{Instrument, Span, field};

pub fn attach_trace_to_http_request(_headers: &mut HeaderMap) {}

pub type TracedHttpClient = ClientWithMiddleware;

pub fn traced_client(client: reqwest::Client) -> TracedHttpClient {
    ClientBuilder::new(client).with(TracingMiddleware).build()
}

#[allow(clippy::disallowed_methods)] // generic helper; grok CLI callers pass a policy-built client to traced_client
pub fn traced_client_new() -> TracedHttpClient {
    traced_client(reqwest::Client::new())
}

#[allow(clippy::disallowed_methods)] // generic middleware helper; callers supply a policy-built client
pub fn traced_client_from_builder(
    builder: reqwest::ClientBuilder,
) -> Result<TracedHttpClient, reqwest::Error> {
    Ok(traced_client(builder.build()?))
}

#[derive(Clone, Debug, Default)]
struct TracingMiddleware;

#[async_trait]
impl Middleware for TracingMiddleware {
    async fn handle(
        &self,
        mut req: reqwest::Request,
        extensions: &mut http::Extensions,
        next: reqwest_middleware::Next<'_>,
    ) -> reqwest_middleware::Result<reqwest::Response> {
        let method = req.method().as_str().to_owned();
        let url = req.url().clone();
        // No active dispatcher → the span has no consumer and would only be
        // downgraded to `log` spam. See `crate::dispatcher_active`.
        let span = if crate::dispatcher_active() {
            tracing::info_span!(
                "http_request",
                otel.kind = "client",
                "http.request.method" = %method,
                "url.full" = %url,
                "http.response.status_code" = field::Empty,
            )
        } else {
            Span::none()
        };

        let result = async move {
            attach_trace_to_http_request(req.headers_mut());
            next.run(req, extensions).await
        }
        .instrument(span.clone())
        .await;

        if let Ok(ref response) = result {
            span.record("http.response.status_code", response.status().as_u16());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn traced_client_returns_response_status() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let client = traced_client_new();
        let resp = client
            .get(format!("{}/missing", server.uri()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 404);
    }
}
