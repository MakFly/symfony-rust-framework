//! US-2.5 (DEV-SFR-10): one test per acceptance criterion.

use std::fmt;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::middleware::map_response;
use axum::response::Response;
use axum::routing::get;
use serde_json::{Value, json};
use symfony_error::{Error, Problem, ProblemLayer, Violation, empty_errors_as_problem};
use tower::ServiceExt;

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
    let mut blank = Violation::new("name", "This value should not be blank.");
    blank.template = Some("This value should not be blank.".to_owned());
    blank
        .parameters
        .insert("{{ value }}".to_owned(), "\"\"".to_owned());
    blank.type_ = Some("urn:uuid:c1051bb4-d103-4f74-8988-acbcafc7fdc3".to_owned());
    let problem = Problem::validation(vec![
        blank,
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
            "detail": "name: This value should not be blank.\nemail: This value is not a valid email address.",
            "violations": [
                {
                    "propertyPath": "name",
                    "title": "This value should not be blank.",
                    "template": "This value should not be blank.",
                    "parameters": {"{{ value }}": "\"\""},
                    "type": "urn:uuid:c1051bb4-d103-4f74-8988-acbcafc7fdc3",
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
