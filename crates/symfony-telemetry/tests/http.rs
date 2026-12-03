//! US-11.1: each HTTP request gets a server span with the OpenTelemetry
//! HTTP attributes.

mod common;

use std::convert::Infallible;

use common::Recorder;
use http::{Request, Response, StatusCode};
use symfony_telemetry::http::http_trace_layer;
use tower::{Layer, ServiceExt, service_fn};
use tracing_subscriber::layer::SubscriberExt;

#[tokio::test]
async fn http_request_gets_server_span_with_semantic_attributes() {
    let recorder = Recorder::default();
    let subscriber = tracing_subscriber::registry().with(recorder.clone());
    let _guard = tracing::subscriber::set_default(subscriber);
    let service = http_trace_layer().layer(service_fn(|_request: Request<String>| async {
        let mut response = Response::new(String::new());
        *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
        Ok::<_, Infallible>(response)
    }));
    let request = Request::post("/orders?token=secret")
        .header("user-agent", "probe/1.0")
        .body(String::new())
        .unwrap();

    service.oneshot(request).await.unwrap();

    assert_eq!(recorder.value("otel.kind").as_deref(), Some("server"));
    assert_eq!(
        recorder.value("http.request.method").as_deref(),
        Some("POST")
    );
    assert_eq!(recorder.value("url.path").as_deref(), Some("/orders"));
    assert_eq!(
        recorder.value("network.protocol.version").as_deref(),
        Some("1.1")
    );
    assert_eq!(
        recorder.value("user_agent.original").as_deref(),
        Some("probe/1.0")
    );
    assert_eq!(
        recorder.value("http.response.status_code").as_deref(),
        Some("500")
    );
    assert_eq!(recorder.value("otel.status_code").as_deref(), Some("ERROR"));
    assert!(
        recorder
            .fields()
            .iter()
            .all(|(_, _, v)| !v.contains("secret"))
    );
}
