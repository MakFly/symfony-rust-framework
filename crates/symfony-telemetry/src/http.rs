//! Server span for each HTTP request, as a tower-http `TraceLayer`.
//!
//! Attributes follow the OpenTelemetry HTTP server conventions:
//! `http.request.method`, `url.path`, `network.protocol.version`,
//! `user_agent.original`, then `http.response.status_code` once the
//! response is ready. A 5xx response sets `otel.status_code = "ERROR"`.
//! The query string is not recorded: it can carry secrets.
//!
//! An incoming `traceparent` header becomes the span's parent, so the
//! request continues the caller's trace.

use std::time::Duration;

use http::{Request, Response};
use tower_http::classify::{ServerErrorsAsFailures, SharedClassifier};
use tower_http::trace::{DefaultOnRequest, MakeSpan, OnResponse, TraceLayer};
use tracing::Span;
use tracing::field::Empty;
use tracing_opentelemetry::OpenTelemetrySpanExt;

use crate::propagation::{HeaderExtractor, extract};
use opentelemetry::trace::TraceContextExt;

/// The `TraceLayer` returned by [`http_trace_layer`].
pub type HttpTraceLayer = TraceLayer<
    SharedClassifier<ServerErrorsAsFailures>,
    HttpMakeSpan,
    DefaultOnRequest,
    HttpOnResponse,
>;

/// Layer that wraps every request in an OpenTelemetry server span.
pub fn http_trace_layer() -> HttpTraceLayer {
    TraceLayer::new_for_http()
        .make_span_with(HttpMakeSpan)
        .on_response(HttpOnResponse)
}

/// Opens the server span for a request.
#[derive(Clone, Copy, Debug, Default)]
pub struct HttpMakeSpan;

impl<B> MakeSpan<B> for HttpMakeSpan {
    fn make_span(&mut self, request: &Request<B>) -> Span {
        let method = request.method().as_str();
        let user_agent = request
            .headers()
            .get(http::header::USER_AGENT)
            .and_then(|value| value.to_str().ok());
        let span = tracing::info_span!(
            "http.server",
            otel.name = method,
            otel.kind = "server",
            otel.status_code = Empty,
            http.request.method = method,
            url.path = request.uri().path(),
            network.protocol.version = protocol_version(request.version()),
            user_agent.original = user_agent,
            http.response.status_code = Empty,
        );
        let parent = extract(&HeaderExtractor(request.headers()));
        if parent.has_active_span() {
            // Fails only when no OpenTelemetry layer is installed: there
            // is then no trace to continue.
            let _ = span.set_parent(parent);
        }
        span
    }
}

/// Records the response status on the server span.
#[derive(Clone, Copy, Debug, Default)]
pub struct HttpOnResponse;

impl<B> OnResponse<B> for HttpOnResponse {
    fn on_response(self, response: &Response<B>, _latency: Duration, span: &Span) {
        let status = response.status();
        span.record("http.response.status_code", status.as_u16());
        if status.is_server_error() {
            span.record("otel.status_code", "ERROR");
        }
    }
}

fn protocol_version(version: http::Version) -> &'static str {
    match version {
        http::Version::HTTP_09 => "0.9",
        http::Version::HTTP_10 => "1.0",
        http::Version::HTTP_2 => "2",
        http::Version::HTTP_3 => "3",
        _ => "1.1",
    }
}
