use fastrace::prelude::*;
use std::borrow::Cow;

// OTLP trace export is unavailable in this build.
pub fn init_fastrace(
    _endpoint: String,
    _name: String,
    _resource_attributes: impl IntoIterator<Item = (String, String)>,
) -> Result<(), String> {
    Err("OTLP trace export is not available in this build".to_string())
}

pub fn current_trace_id() -> Option<String> {
    SpanContext::current_local_parent().map(|current| current.encode_w3c_traceparent())
}

pub fn local_or_random_span_ctx() -> SpanContext {
    SpanContext::current_local_parent().unwrap_or_else(SpanContext::random)
}

pub fn enter_span_with_traceparent(name: impl Into<Cow<'static, str>>, traceparent: &str) -> Span {
    if let Some(span_ctx) = SpanContext::decode_w3c_traceparent(traceparent) {
        Span::root(name, span_ctx)
    } else {
        Span::enter_with_local_parent(name)
    }
}

#[allow(dead_code)]
pub type FastraceChannel = fastrace_tonic::FastraceClientService<tonic::transport::Channel>;

pub fn fastrace_channel(
    channel: tonic::transport::Channel,
) -> fastrace_tonic::FastraceClientService<tonic::transport::Channel> {
    tower::ServiceBuilder::new()
        .layer(fastrace_tonic::FastraceClientLayer)
        .service(channel)
}

#[derive(Clone)]
#[allow(dead_code)]
pub struct TraceparentMiddleware;

#[async_trait::async_trait]
impl reqwest_middleware::Middleware for TraceparentMiddleware {
    async fn handle(
        &self,
        mut req: reqwest::Request,
        extensions: &mut http::Extensions,
        next: reqwest_middleware::Next<'_>,
    ) -> reqwest_middleware::Result<reqwest::Response> {
        req.headers_mut()
            .extend(fastrace_reqwest::traceparent_headers());
        next.run(req, extensions).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_fastrace_reports_unavailable() {
        let err = init_fastrace(
            "http://127.0.0.1:4317".to_string(),
            "test-service".to_string(),
            None::<(String, String)>,
        )
        .expect_err("OTLP trace export must fail when unavailable");
        assert_eq!(err, "OTLP trace export is not available in this build");
    }
}
