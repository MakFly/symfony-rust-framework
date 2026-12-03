//! US-11.1: the trace context goes from an HTTP request to the message it
//! dispatches.

mod common;

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use common::OtelRecorder;
use http::{HeaderMap, HeaderValue, Request, Response};
use opentelemetry::Context;
use opentelemetry::trace::{SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState};
use symfony_telemetry::http::http_trace_layer;
use symfony_telemetry::propagation::{HeaderExtractor, extract, inject, inject_current};
use tower::{Layer, ServiceExt, service_fn};
use tracing_subscriber::layer::SubscriberExt;

const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const CALLER_SPAN_ID: &str = "00f067aa0ba902b7";

#[tokio::test]
async fn http_request_trace_context_reaches_dispatched_message() {
    let tracer = OtelRecorder::default();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(tracer.clone()));
    let _guard = tracing::subscriber::set_default(subscriber);

    // The handler dispatches a message whose headers get the current trace.
    let sent: Arc<Mutex<HashMap<String, String>>> = Arc::default();
    let outbox = sent.clone();
    let service = http_trace_layer().layer(service_fn(move |_request: Request<String>| {
        let outbox = outbox.clone();
        async move {
            inject_current(&mut *outbox.lock().unwrap());
            Ok::<_, Infallible>(Response::new(String::new()))
        }
    }));
    let request = Request::builder()
        .uri("/orders")
        .header("traceparent", format!("00-{TRACE_ID}-{CALLER_SPAN_ID}-01"))
        .body(String::new())
        .unwrap();

    service.oneshot(request).await.unwrap();

    // The HTTP span continues the caller's trace.
    let http = tracer.span("GET");
    assert_eq!(http.context.trace_id().to_string(), TRACE_ID);
    assert_eq!(
        http.parent.map(|id| id.to_string()).as_deref(),
        Some(CALLER_SPAN_ID)
    );
    // The message's parent is the local HTTP span, not the remote caller.
    let message_headers = sent.lock().unwrap().clone();
    let consumer = extract(&message_headers);
    let span_context = consumer.span().span_context().clone();
    assert_eq!(span_context.trace_id().to_string(), TRACE_ID);
    assert_eq!(span_context.span_id(), http.context.span_id());
    assert!(span_context.is_sampled());
}

fn context(trace_id: u128, state: TraceState) -> Context {
    let span = SpanContext::new(
        TraceId::from(trace_id),
        SpanId::from(7),
        TraceFlags::SAMPLED,
        false,
        state,
    );
    Context::new().with_remote_span_context(span)
}

#[test]
fn inject_clears_a_stale_tracestate() {
    let mut carrier: HashMap<String, String> = HashMap::new();
    let old_state = TraceState::from_key_value([("vendor", "old")]).unwrap();
    inject(&context(1, old_state), &mut carrier);
    assert_eq!(carrier["tracestate"], "vendor=old");

    inject(&context(2, TraceState::NONE), &mut carrier);

    let extracted = extract(&carrier);
    let span = extracted.span();
    assert_eq!(span.span_context().trace_id(), TraceId::from(2));
    assert_eq!(span.span_context().trace_state().header(), "");
}

#[test]
fn extract_combines_tracestate_header_lines() {
    let mut headers = HeaderMap::new();
    let traceparent = format!("00-{TRACE_ID}-{CALLER_SPAN_ID}-01");
    headers.insert("traceparent", HeaderValue::from_str(&traceparent).unwrap());
    headers.append("tracestate", HeaderValue::from_static("first=1"));
    headers.append("tracestate", HeaderValue::from_static("second=2"));

    let extracted = extract(&HeaderExtractor(&headers));

    let span = extracted.span();
    let state = span.span_context().trace_state();
    assert_eq!(state.get("first"), Some("1"));
    assert_eq!(state.get("second"), Some("2"));
}
