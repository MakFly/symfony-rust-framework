//! Server span for each HTTP request, as a tower-http `TraceLayer`.
//!
//! Attributes follow the OpenTelemetry HTTP server conventions:
//! `http.request.method`, `http.route`, `url.path`,
//! `network.protocol.version`, `user_agent.original`, then the numeric
//! `http.response.status_code` once the response is ready. A 5xx response
//! or a service error sets `otel.status_code = "ERROR"`; a service error
//! sets `error.type = "_OTHER"` and its text is never recorded.
//!
//! Paths can carry secrets (reset tokens, signed ids), so no raw path is
//! recorded. When the router provides the matched route template (axum
//! `MatchedPath`, such as `/reset/{token}`), both `http.route` and
//! `url.path` record the template. Otherwise `url.path` is the path with
//! each segment that contains a digit or is longer than 16 bytes replaced
//! by `{redacted}`. The query string is never recorded.
//!
//! A failure (5xx response or service error) also emits an `ERROR` event
//! "response failed" in the span, with the status code or `error.type`.
//!
//! An incoming valid `traceparent` header becomes the span's parent, so
//! the request continues the caller's trace. Without one, the request
//! starts a new trace, never a child of the span active on the connection.

use std::time::Duration;

use axum::extract::MatchedPath;
use http::{Request, Response};
use tower_http::classify::{ServerErrorsAsFailures, ServerErrorsFailureClass, SharedClassifier};
use tower_http::trace::{
    DefaultOnBodyChunk, DefaultOnEos, DefaultOnRequest, MakeSpan, OnFailure, OnResponse, TraceLayer,
};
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
    DefaultOnBodyChunk,
    DefaultOnEos,
    HttpOnFailure,
>;

/// Layer that wraps every request in an OpenTelemetry server span.
pub fn http_trace_layer() -> HttpTraceLayer {
    TraceLayer::new_for_http()
        .make_span_with(HttpMakeSpan)
        .on_response(HttpOnResponse)
        .on_failure(HttpOnFailure)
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
        let route = request
            .extensions()
            .get::<MatchedPath>()
            .map(MatchedPath::as_str);
        let name = match route {
            Some(route) => format!("{method} {route}"),
            None => method.to_owned(),
        };
        // `parent: None`: without a valid `traceparent`, a new trace.
        let span = tracing::info_span!(
            parent: None,
            "http.server",
            otel.name = name.as_str(),
            otel.kind = "server",
            otel.status_code = Empty,
            error.type = Empty,
            http.request.method = method,
            http.route = route,
            url.path = route.map_or_else(|| redact_path(request.uri().path()), str::to_owned),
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
        // i64: tracing-opentelemetry turns a u64 into a string attribute.
        span.record("http.response.status_code", i64::from(status.as_u16()));
        if status.is_server_error() {
            span.record("otel.status_code", "ERROR");
        }
    }
}

/// Marks the span as failed and emits an `ERROR` event, without the error
/// text, which can carry secrets (a signed URL in an upstream error).
#[derive(Clone, Copy, Debug, Default)]
pub struct HttpOnFailure;

impl OnFailure<ServerErrorsFailureClass> for HttpOnFailure {
    fn on_failure(&mut self, failure: ServerErrorsFailureClass, _latency: Duration, span: &Span) {
        span.record("otel.status_code", "ERROR");
        match failure {
            ServerErrorsFailureClass::StatusCode(status) => {
                let status = i64::from(status.as_u16());
                tracing::error!(parent: span, http.response.status_code = status, "response failed");
            }
            ServerErrorsFailureClass::Error(_) => {
                span.record("error.type", "_OTHER");
                tracing::error!(parent: span, error.type = "_OTHER", "response failed");
            }
        }
    }
}

/// Replaces each path segment that contains a digit or is longer than
/// 16 bytes with `{redacted}`.
fn redact_path(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            if segment.len() > 16 || segment.bytes().any(|b| b.is_ascii_digit()) {
                "{redacted}"
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join("/")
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
