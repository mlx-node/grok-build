use http::Request;
use std::task::{Context, Poll};
use tonic::transport::Channel;
use tonic::{Status, metadata::MetadataMap};
use tower::{Layer, Service, ServiceBuilder};
use tower_http::classify::{GrpcErrorsAsFailures, SharedClassifier};
use tower_http::trace::{MakeSpan, Trace, TraceLayer};
use tracing::Span;

pub type TracedChannel = Trace<
    InjectTraceContextService<Channel>,
    SharedClassifier<GrpcErrorsAsFailures>,
    MakeClientSpan,
>;

/// Wraps the input channel with a tracing layer.
pub fn traced_channel(channel: Channel) -> TracedChannel {
    ServiceBuilder::new()
        .layer(TraceLayer::new_for_grpc().make_span_with(MakeClientSpan))
        .layer(InjectTraceContextLayer)
        .service(channel)
}

/// Implements the [`MakeSpan`] trait, to trace outgoing gRPC requests.
#[derive(Debug, Clone, Copy)]
pub struct MakeClientSpan;

impl<B> MakeSpan<B> for MakeClientSpan {
    fn make_span(&mut self, request: &Request<B>) -> Span {
        // No active dispatcher → the span has no consumer and would only be
        // downgraded to `log` spam. See `crate::dispatcher_active`.
        if !crate::dispatcher_active() {
            return Span::none();
        }
        tracing::info_span!(
            "grpc_request",
            otel.kind = "client",
            method = %request.method(),
            uri = %request.uri(),
            version = ?request.version(),
        )
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct InjectTraceContextLayer;

impl<S> Layer<S> for InjectTraceContextLayer {
    type Service = InjectTraceContextService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        InjectTraceContextService { inner }
    }
}

#[derive(Clone, Debug)]
pub struct InjectTraceContextService<S> {
    inner: S,
}

impl<S, B> Service<Request<B>> for InjectTraceContextService<S>
where
    S: Service<Request<B>>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<B>) -> Self::Future {
        crate::http_client::attach_trace_to_http_request(req.headers_mut());
        self.inner.call(req)
    }
}

/// No-op gRPC trace context injection.
pub fn attach_trace_to_grpc_request_mut(_metadata: &mut MetadataMap) {}

pub fn current_traceparent() -> Option<String> {
    None
}

pub fn attach_trace_to_grpc_request<T>(
    mut request: tonic::Request<T>,
) -> Result<tonic::Request<T>, Status> {
    attach_trace_to_grpc_request_mut(request.metadata_mut());
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::Empty;
    use std::convert::Infallible;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tower_http::classify::GrpcFailureClass;

    type EmptyBody = Empty<bytes::Bytes>;

    #[derive(Clone)]
    struct CaptureService {
        response_grpc_status: Option<&'static str>,
    }

    impl CaptureService {
        fn with_grpc_status(status: &'static str) -> Self {
            Self {
                response_grpc_status: Some(status),
            }
        }
    }

    impl<B> Service<Request<B>> for CaptureService {
        type Response = http::Response<EmptyBody>;
        type Error = Infallible;
        type Future = std::future::Ready<Result<Self::Response, Self::Error>>;

        fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, _req: Request<B>) -> Self::Future {
            let mut builder = http::Response::builder().status(200);
            if let Some(status) = self.response_grpc_status {
                builder = builder.header("grpc-status", status);
            }
            std::future::ready(Ok(builder.body(Empty::new()).unwrap()))
        }
    }

    fn post_req() -> Request<EmptyBody> {
        Request::builder()
            .method("POST")
            .uri("http://svc/package.Service/Method")
            .body(Empty::new())
            .unwrap()
    }

    #[test]
    fn make_client_span_without_dispatcher_is_none() {
        assert!(MakeClientSpan.make_span(&post_req()).is_none());
    }

    #[test]
    fn make_client_span_with_scoped_dispatcher_is_enabled() {
        let _guard = tracing::subscriber::set_default(tracing_subscriber::registry());
        assert!(!MakeClientSpan.make_span(&post_req()).is_disabled());
    }

    #[tokio::test]
    async fn grpc_status_non_ok_invokes_on_failure_classifier() {
        let _guard = tracing::subscriber::set_default(tracing_subscriber::registry());

        let failures: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let failures_cb = Arc::clone(&failures);

        let capture = CaptureService::with_grpc_status("13");
        let mut svc = ServiceBuilder::new()
            .layer(
                TraceLayer::new_for_grpc()
                    .make_span_with(MakeClientSpan)
                    .on_failure(
                        move |class: GrpcFailureClass,
                              _latency: Duration,
                              _span: &tracing::Span| {
                            failures_cb.lock().unwrap().push(class.to_string());
                        },
                    ),
            )
            .layer(InjectTraceContextLayer)
            .service(capture);

        let fut = Service::call(&mut svc, post_req());
        let _ = fut.await.unwrap();

        let recorded = failures.lock().unwrap().clone();
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        assert!(
            recorded[0].contains("13") || recorded[0].to_lowercase().contains("code"),
            "{}",
            recorded[0]
        );
    }

    #[tokio::test]
    async fn grpc_status_ok_does_not_invoke_on_failure() {
        let _guard = tracing::subscriber::set_default(tracing_subscriber::registry());

        let failures: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let failures_cb = Arc::clone(&failures);

        let capture = CaptureService::with_grpc_status("0");
        let mut svc = ServiceBuilder::new()
            .layer(
                TraceLayer::new_for_grpc()
                    .make_span_with(MakeClientSpan)
                    .on_failure(
                        move |class: GrpcFailureClass,
                              _latency: Duration,
                              _span: &tracing::Span| {
                            failures_cb.lock().unwrap().push(class.to_string());
                        },
                    ),
            )
            .layer(InjectTraceContextLayer)
            .service(capture);

        let fut = Service::call(&mut svc, post_req());
        let _ = fut.await.unwrap();

        assert!(failures.lock().unwrap().is_empty());
    }
}
