//! US-11.1: the trace context goes from an HTTP request to the message it
//! dispatches.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use http::{Request, Response};
use opentelemetry::trace::TraceContextExt;
use symfony_telemetry::http::http_trace_layer;
use symfony_telemetry::propagation::{extract, inject_current};
use tower::{Layer, ServiceExt, service_fn};
use tracing_subscriber::layer::SubscriberExt;

const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";

#[tokio::test]
async fn http_request_trace_context_reaches_dispatched_message() {
    let subscriber = tracing_subscriber::registry().with(tracing_opentelemetry::layer());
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
        .header("traceparent", format!("00-{TRACE_ID}-00f067aa0ba902b7-01"))
        .body(String::new())
        .unwrap();

    service.oneshot(request).await.unwrap();

    // The consumer side continues the same trace.
    let message_headers = sent.lock().unwrap().clone();
    let consumer = extract(&message_headers);
    let span_context = consumer.span().span_context().clone();
    assert!(
        span_context.is_valid(),
        "message headers: {message_headers:?}"
    );
    assert_eq!(span_context.trace_id().to_string(), TRACE_ID);
    assert!(span_context.is_sampled());
}
