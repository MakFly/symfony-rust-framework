//! US-2.5 (DEV-SFR-10): one test per acceptance criterion, then one test per
//! review finding.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::middleware::map_response;
use axum::response::Response;
use axum::routing::get;
use axum::{Extension, Router};
use serde_json::{Value, json};
use symfony_error::{Error, Problem, ProblemLayer, Violation, empty_errors_as_problem};
use tower::{BoxError, Layer, Service, ServiceExt, service_fn};

#[derive(Debug)]
struct DatabaseDown;

impl fmt::Display for DatabaseDown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("connection refused on 10.0.0.5:5432")
    }
}

impl std::error::Error for DatabaseDown {}

#[derive(Debug)]
struct LoadFailed(DatabaseDown);

impl fmt::Display for LoadFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("could not load user 42")
    }
}

impl std::error::Error for LoadFailed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

async fn failing() -> Result<&'static str, Error> {
    Err(LoadFailed(DatabaseDown))?
}

async fn panicking() -> &'static str {
    panic!("index out of bounds in invoice 7")
}

fn app(debug: bool) -> Router {
    Router::new()
        .route("/error", get(failing))
        .route("/panic", get(panicking))
        .layer(ProblemLayer::new(debug))
}

async fn send(router: Router, method: &str, uri: &str) -> Response {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    router.oneshot(request).await.unwrap()
}

async fn problem_body(response: Response) -> Value {
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/problem+json"
    );
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn unhandled_error_and_panic_render_problem_json_with_type_title_status() {
    for uri in ["/error", "/panic"] {
        let response = send(app(false), "GET", uri).await;
        assert_eq!(
            response.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "{uri}"
        );
        let body = problem_body(response).await;
        assert_eq!(
            body["type"], "https://tools.ietf.org/html/rfc2616#section-10",
            "{uri}"
        );
        assert_eq!(body["title"], "An error occurred", "{uri}");
        assert_eq!(body["status"], 500, "{uri}");
    }
}

#[tokio::test]
async fn prod_500_has_no_detail_and_dev_500_has_message_and_trace() {
    let prod_expected = json!({
        "type": "https://tools.ietf.org/html/rfc2616#section-10",
        "title": "An error occurred",
        "status": 500,
    });
    for uri in ["/error", "/panic"] {
        let body = problem_body(send(app(false), "GET", uri).await).await;
        assert_eq!(body, prod_expected, "{uri}");
    }

    let error = problem_body(send(app(true), "GET", "/error").await).await;
    assert_eq!(error["status"], 500);
    assert_eq!(error["detail"], "could not load user 42");
    assert_eq!(error["class"], "problem::LoadFailed");
    assert_eq!(
        error["trace"],
        json!(["connection refused on 10.0.0.5:5432"])
    );

    let panic = problem_body(send(app(true), "GET", "/panic").await).await;
    assert_eq!(panic["status"], 500);
    assert_eq!(panic["detail"], "index out of bounds in invoice 7");
}

#[tokio::test]
async fn validation_problem_lists_violations_with_property_path_and_title() {
    let mut short = Violation::new(
        "name",
        "This value is too short. It should have 3 characters or more.",
    );
    short.template =
        Some("This value is too short. It should have {{ limit }} characters or more.".to_owned());
    short
        .parameters
        .insert("{{ limit }}".to_owned(), "3".to_owned());
    short.type_ = Some("urn:uuid:9ff3fdc4-b214-49db-8718-39c315e33d45".to_owned());
    let problem = Problem::validation(vec![
        short,
        Violation::new("email", "This value is not a valid email address."),
    ]);

    let response = axum::response::IntoResponse::into_response(problem);
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        problem_body(response).await,
        json!({
            "type": "https://symfony.com/errors/validation",
            "title": "Validation Failed",
            "status": 422,
            "detail": "name: This value is too short. It should have 3 characters or more.\nemail: This value is not a valid email address.",
            "violations": [
                {
                    "propertyPath": "name",
                    "title": "This value is too short. It should have 3 characters or more.",
                    "template": "This value is too short. It should have {{ limit }} characters or more.",
                    "parameters": {"{{ limit }}": "3"},
                    "type": "urn:uuid:9ff3fdc4-b214-49db-8718-39c315e33d45",
                },
                {
                    "propertyPath": "email",
                    "title": "This value is not a valid email address.",
                },
            ],
        })
    );
}

#[tokio::test]
async fn axum_404_and_405_render_as_problem_when_the_app_opts_in() {
    let router = Router::new()
        .route("/users", get(|| async { "users" }))
        .layer(map_response(empty_errors_as_problem));

    let not_found = send(router.clone(), "GET", "/missing").await;
    assert_eq!(not_found.status(), StatusCode::NOT_FOUND);
    assert_eq!(problem_body(not_found).await["status"], 404);

    let not_allowed = send(router.clone(), "DELETE", "/users").await;
    assert_eq!(not_allowed.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert!(not_allowed.headers().contains_key(header::ALLOW));
    assert_eq!(problem_body(not_allowed).await["status"], 405);

    let ok = send(router, "GET", "/users").await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(to_bytes(ok.into_body(), usize::MAX).await.unwrap(), "users");
}

const PUBLIC_500: &str = r#"{"type":"https://tools.ietf.org/html/rfc2616#section-10","title":"An error occurred","status":500}"#;

// Finding 2: a handler-built 500 problem keeps its detail out of production.
#[tokio::test]
async fn handler_set_500_detail_is_rendered_only_in_debug() {
    async fn sql_failure() -> Problem {
        Problem::new(StatusCode::INTERNAL_SERVER_ERROR)
            .with_detail("SQLSTATE[28P01] password=hunter2")
    }
    let router = |debug| {
        Router::new()
            .route("/", get(sql_failure))
            .layer(ProblemLayer::new(debug))
    };

    let prod = send(router(false), "GET", "/").await;
    let bytes = to_bytes(prod.into_body(), usize::MAX).await.unwrap();
    assert_eq!(bytes, PUBLIC_500);

    let bare = Router::new().route("/", get(sql_failure));
    let bytes = to_bytes(send(bare, "GET", "/").await.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(bytes, PUBLIC_500);

    let dev = problem_body(send(router(true), "GET", "/").await).await;
    assert_eq!(dev["detail"], "SQLSTATE[28P01] password=hunter2");
}

struct NeverReady;

impl Service<Request<Body>> for NeverReady {
    type Response = Response;
    type Error = BoxError;
    type Future = std::future::Ready<Result<Response, BoxError>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        Poll::Ready(Err("backend overloaded".into()))
    }

    fn call(&mut self, _: Request<Body>) -> Self::Future {
        std::future::ready(Ok(Response::new(Body::empty())))
    }
}

// Finding 3: `call` and `poll_ready` errors of the inner service become
// problem responses.
#[tokio::test]
async fn tower_call_and_poll_ready_errors_render_as_problem() {
    let failing = service_fn(|_: Request<Body>| async {
        Err::<Response, BoxError>("request timed out".into())
    });
    let request = || Request::new(Body::empty());

    let response = ProblemLayer::new(true)
        .layer(failing)
        .oneshot(request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(problem_body(response).await["detail"], "request timed out");

    let response = ProblemLayer::new(true)
        .layer(NeverReady)
        .oneshot(request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(problem_body(response).await["detail"], "backend overloaded");
}

// Finding 4: a panic in debug mode names its location.
#[tokio::test]
async fn dev_panic_trace_names_the_panic_location() {
    let body = problem_body(send(app(true), "GET", "/panic").await).await;
    let location = body["trace"][0].as_str().unwrap();
    assert!(location.starts_with(file!()), "{location}");
}

// Finding 6: replacing an empty body drops its stale `Content-Length`;
// axum then sets the real one from the new body.
#[tokio::test]
async fn empty_error_with_content_length_loses_the_stale_length() {
    let router = Router::new()
        .route(
            "/",
            get(|| async { (StatusCode::NOT_FOUND, [(header::CONTENT_LENGTH, "0")]) }),
        )
        .layer(map_response(empty_errors_as_problem));
    let response = send(router, "GET", "/").await;
    let length = response.headers()[header::CONTENT_LENGTH].clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(length, bytes.len().to_string().as_str());
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["status"],
        404
    );
}

#[derive(Clone)]
struct Marker;

// Finding 7: debug mode swaps the body but keeps headers and extensions.
#[tokio::test]
async fn dev_problem_keeps_headers_and_extensions() {
    let router = Router::new()
        .route(
            "/",
            get(|| async {
                (
                    [(header::SET_COOKIE, "session=; Max-Age=0")],
                    Extension(Marker),
                    Error::from(LoadFailed(DatabaseDown)),
                )
            }),
        )
        .layer(ProblemLayer::new(true));
    let response = send(router, "GET", "/").await;
    assert_eq!(
        response.headers()[header::SET_COOKIE],
        "session=; Max-Age=0"
    );
    assert!(response.extensions().get::<Marker>().is_some());
    assert_eq!(
        problem_body(response).await["detail"],
        "could not load user 42"
    );
}

// Finding 8: the rejected input never leaves in a violation.
#[test]
fn violation_never_serializes_the_value_parameter() {
    let mut password = Violation::new("password", "This password has been leaked.");
    password
        .parameters
        .insert("{{ value }}".to_owned(), "hunter2".to_owned());
    let mut short = Violation::new("name", "Too short.");
    short
        .parameters
        .insert("{{ value }}".to_owned(), "ab".to_owned());
    short
        .parameters
        .insert("{{ limit }}".to_owned(), "3".to_owned());
    assert_eq!(
        serde_json::to_value([password, short]).unwrap(),
        json!([
            {"propertyPath": "password", "title": "This password has been leaked."},
            {"propertyPath": "name", "title": "Too short.", "parameters": {"{{ limit }}": "3"}},
        ])
    );
}

// Finding 9: `?` works on `tower::BoxError`.
#[tokio::test]
async fn question_mark_accepts_a_tower_box_error() {
    async fn upstream() -> Result<&'static str, Error> {
        let result: Result<&'static str, BoxError> = Err("upstream refused".into());
        Ok(result?)
    }
    let router = Router::new()
        .route("/", get(upstream))
        .layer(ProblemLayer::new(true));
    let body = problem_body(send(router, "GET", "/").await).await;
    assert_eq!(body["detail"], "upstream refused");
}

#[derive(Clone, Default)]
struct FailsReady {
    polls: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
}

impl Service<Request<Body>> for FailsReady {
    type Response = Response;
    type Error = BoxError;
    type Future = std::future::Ready<Result<Response, BoxError>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        Poll::Ready(Err("backend gone".into()))
    }

    fn call(&mut self, _: Request<Body>) -> Self::Future {
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::future::ready(Ok(Response::new(Body::empty())))
    }
}

// Round 2, finding 1: a `poll_ready` error is terminal, the inner service is
// never polled or called afterwards.
#[tokio::test]
async fn poll_ready_error_is_terminal() {
    let inner = FailsReady::default();
    let (polls, calls) = (inner.polls.clone(), inner.calls.clone());
    let mut service = ProblemLayer::new(false).layer(inner);
    for _ in 0..2 {
        let response = service
            .ready()
            .await
            .unwrap()
            .call(Request::new(Body::empty()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
    assert_eq!(polls.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

// Round 2, finding 4: the debug body drops the old `Content-Encoding`.
#[tokio::test]
async fn dev_problem_drops_the_old_content_encoding() {
    let router = Router::new()
        .route(
            "/",
            get(|| async {
                (
                    [(header::CONTENT_ENCODING, "gzip")],
                    Error::from(LoadFailed(DatabaseDown)),
                )
            }),
        )
        .layer(ProblemLayer::new(true));
    let response = send(router, "GET", "/").await;
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
    assert_eq!(
        problem_body(response).await["detail"],
        "could not load user 42"
    );
}

async fn unavailable(mut response: Response) -> Response {
    *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, "30".parse().unwrap());
    response
}

// Round 2, finding 5: debug mode keeps a status set by an inner middleware.
#[tokio::test]
async fn dev_problem_keeps_the_status_set_by_an_inner_middleware() {
    let router = Router::new()
        .route("/error", get(failing))
        .layer(map_response(unavailable))
        .layer(ProblemLayer::new(true));
    let response = send(router, "GET", "/error").await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::RETRY_AFTER], "30");
    let body = problem_body(response).await;
    assert_eq!(body["status"], 503);
    assert_eq!(body["detail"], "could not load user 42");
}

// Round 2, finding 6: a tower error keeps its concrete class.
#[tokio::test]
async fn tower_error_keeps_its_concrete_class() {
    let failing = service_fn(|_: Request<Body>| async {
        Err::<Response, LoadFailed>(LoadFailed(DatabaseDown))
    });
    let response = ProblemLayer::new(true)
        .layer(failing)
        .oneshot(Request::new(Body::empty()))
        .await
        .unwrap();
    assert_eq!(problem_body(response).await["class"], "problem::LoadFailed");
}

// Round 2, finding 7: a handler-built 500 renders what the handler set, and
// gets no `class` or `trace` (the documented rule).
#[tokio::test]
async fn dev_handler_built_500_has_its_detail_and_no_trace() {
    let router = Router::new()
        .route(
            "/",
            get(|| async {
                Problem::new(StatusCode::INTERNAL_SERVER_ERROR).with_detail("cache warmup failed")
            }),
        )
        .layer(ProblemLayer::new(true));
    assert_eq!(
        problem_body(send(router, "GET", "/").await).await,
        json!({
            "type": "https://tools.ietf.org/html/rfc2616#section-10",
            "title": "An error occurred",
            "status": 500,
            "detail": "cache warmup failed",
        })
    );
}

// DEV-SFR-81: the profiler reads the full problem in debug mode only.
#[tokio::test]
async fn unhandled_problem_is_readable_in_debug_mode_only() {
    let response = send(app(true), "GET", "/error").await;
    let problem = Problem::unhandled(response.extensions()).expect("debug mode keeps it");
    assert_eq!(problem.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(problem.detail(), Some("could not load user 42"));
    assert!(problem.class().unwrap().ends_with("LoadFailed"));
    assert_eq!(
        problem.trace(),
        Some(&["connection refused on 10.0.0.5:5432".to_owned()][..])
    );
    let panicked = send(app(true), "GET", "/panic").await;
    let problem = Problem::unhandled(panicked.extensions()).expect("a panic too");
    assert_eq!(problem.detail(), Some("index out of bounds in invoice 7"));
    assert!(problem.is_panic());
    assert!(
        !Problem::unhandled(response.extensions())
            .unwrap()
            .is_panic()
    );

    for uri in ["/error", "/panic"] {
        let response = send(app(false), "GET", uri).await;
        assert!(Problem::unhandled(response.extensions()).is_none(), "{uri}");
    }
}
