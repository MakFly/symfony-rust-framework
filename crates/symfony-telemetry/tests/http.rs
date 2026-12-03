//! US-11.1: each HTTP request gets a server span with the OpenTelemetry
//! HTTP attributes, and no secret from the request reaches it.

mod common;

use std::convert::Infallible;

use axum::Router;
use axum::routing::get;
use common::{OtelRecorder, Recorder};
use http::{Request, Response, StatusCode};
use opentelemetry::Value;
use opentelemetry::trace::Status;
use symfony_telemetry::http::http_trace_layer;
use tower::{Layer, ServiceExt, service_fn};
use tracing_subscriber::layer::SubscriberExt;

fn failing_service() -> impl tower::Service<
    Request<String>,
    Response = Response<String>,
    Error = Infallible,
    Future = impl Send,
> + Clone {
    service_fn(|_request: Request<String>| async {
        let mut response = Response::new(String::new());
        *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
        Ok::<_, Infallible>(response)
    })
}

#[tokio::test]
async fn http_request_gets_server_span_with_semantic_attributes() {
    let recorder = Recorder::default();
    let subscriber = tracing_subscriber::registry().with(recorder.clone());
    let _guard = tracing::subscriber::set_default(subscriber);
    let service = http_trace_layer().layer(failing_service());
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

#[tokio::test]
async fn path_secrets_are_never_recorded() {
    let recorder = Recorder::default();
    let subscriber = tracing_subscriber::registry().with(recorder.clone());
    let _guard = tracing::subscriber::set_default(subscriber);
    let token = "k7Qz9vLpX2mWn4Rt";

    // Matched route: the template is recorded.
    let router = Router::new()
        .route("/reset/{token}", get(|| async { "ok" }))
        .layer(http_trace_layer());
    let request = Request::get(format!("/reset/{token}"))
        .body(axum::body::Body::empty())
        .unwrap();
    router.oneshot(request).await.unwrap();
    assert_eq!(
        recorder.value("http.route").as_deref(),
        Some("/reset/{token}")
    );
    assert_eq!(
        recorder.value("otel.name").as_deref(),
        Some("GET /reset/{token}")
    );

    // No route: the path is redacted.
    let service = http_trace_layer().layer(failing_service());
    let request = Request::get("/reset/abcdefghijklmnopqrst/confirm")
        .body(String::new())
        .unwrap();
    service.oneshot(request).await.unwrap();
    let paths: Vec<String> = recorder
        .fields()
        .into_iter()
        .filter(|(_, field, _)| field == "url.path")
        .map(|(_, _, value)| value)
        .collect();
    assert_eq!(
        paths,
        ["/reset/{token}", "/reset/{redacted}/confirm"],
        "template when routed, redacted otherwise"
    );
    for (span, field, value) in recorder.fields() {
        assert!(
            !value.contains(token) && !value.contains("abcdefghijklmnopqrst"),
            "path secret leaked in {span}.{field}: {value}"
        );
    }
}

#[tokio::test]
async fn service_error_text_is_never_recorded() {
    let recorder = Recorder::default();
    let subscriber = tracing_subscriber::registry().with(recorder.clone());
    let _guard = tracing::subscriber::set_default(subscriber);
    let service = http_trace_layer().layer(service_fn(|_request: Request<String>| async {
        Err::<Response<String>, _>("upstream https://bucket/file?sig=SIGNED-SECRET".to_owned())
    }));

    let result = service.oneshot(Request::new(String::new())).await;

    assert!(result.is_err());
    assert_eq!(recorder.value("otel.status_code").as_deref(), Some("ERROR"));
    assert_eq!(recorder.value("error.type").as_deref(), Some("_OTHER"));
    for (span, field, value) in recorder.fields() {
        assert!(
            !value.contains("SIGNED-SECRET"),
            "error text leaked in {span}.{field}: {value}"
        );
    }
}

#[tokio::test]
async fn response_status_code_is_numeric_in_opentelemetry() {
    let tracer = OtelRecorder::default();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(tracer.clone()));
    let _guard = tracing::subscriber::set_default(subscriber);
    let service = http_trace_layer().layer(failing_service());

    service.oneshot(Request::new(String::new())).await.unwrap();

    let span = tracer.span("GET");
    assert_eq!(
        span.attribute("http.response.status_code"),
        Some(Value::I64(500))
    );
    assert!(matches!(span.status, Status::Error { .. }));
}

#[tokio::test]
async fn request_without_traceparent_starts_a_new_trace() {
    let tracer = OtelRecorder::default();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(tracer.clone()));
    let _guard = tracing::subscriber::set_default(subscriber);
    let connection = tracing::info_span!("connection");
    let _entered = connection.enter();
    let service = http_trace_layer().layer(failing_service());
    let request = Request::builder()
        .header("traceparent", "not-a-traceparent")
        .body(String::new())
        .unwrap();

    service.oneshot(request).await.unwrap();

    let connection = tracer.span("connection");
    let http = tracer.span("GET");
    assert_eq!(http.parent, None);
    assert_ne!(http.context.trace_id(), connection.context.trace_id());
}

#[tokio::test]
async fn matched_route_records_template_as_path() {
    let recorder = Recorder::default();
    let subscriber = tracing_subscriber::registry().with(recorder.clone());
    let _guard = tracing::subscriber::set_default(subscriber);
    let router = Router::new()
        .route("/reset/{token}", get(|| async { "ok" }))
        .layer(http_trace_layer());
    // Short, letters only: the redaction rule alone would keep it.
    let request = Request::get("/reset/abcdefgh")
        .body(axum::body::Body::empty())
        .unwrap();

    router.oneshot(request).await.unwrap();

    assert_eq!(
        recorder.value("url.path").as_deref(),
        Some("/reset/{token}")
    );
    for (span, field, value) in recorder.fields() {
        assert!(
            !value.contains("abcdefgh"),
            "token leaked in {span}.{field}: {value}"
        );
    }
}

#[tokio::test]
async fn failure_emits_an_error_event() {
    let recorder = Recorder::default();
    let subscriber = tracing_subscriber::registry().with(recorder.clone());
    let _guard = tracing::subscriber::set_default(subscriber);
    let service = http_trace_layer().layer(service_fn(|_request: Request<String>| async {
        let mut response = Response::new(String::new());
        *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        Ok::<_, Infallible>(response)
    }));

    service.oneshot(Request::new(String::new())).await.unwrap();

    let fields = recorder.fields();
    let (event, _, _) = fields
        .iter()
        .find(|(_, field, value)| field == "message" && value == "response failed")
        .expect("a response failed event");
    let of_event = |name: &str| {
        fields
            .iter()
            .find(|(owner, field, _)| owner == event && field == name)
            .map(|(_, _, value)| value.as_str())
    };
    assert_eq!(of_event("level"), Some("ERROR"));
    assert_eq!(of_event("span"), Some("http.server"));
    assert_eq!(of_event("http.response.status_code"), Some("503"));
}
