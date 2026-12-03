//! The 404 of an unmatched route: HTML for a browser, a problem otherwise.

use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use symfony_error::NotFoundPage;

const BROWSER: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

fn accept(value: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT, HeaderValue::from_str(value).unwrap());
    headers
}

/// The router's 404: no body, no `Content-Type`, the profiler's token.
fn bare_404() -> Response {
    let mut response = StatusCode::NOT_FOUND.into_response();
    response
        .headers_mut()
        .insert("x-debug-token", HeaderValue::from_static("abc123"));
    response
}

async fn body(response: Response) -> String {
    String::from_utf8(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

#[tokio::test]
async fn a_browser_gets_the_html_page_with_the_path_escaped() {
    let response =
        NotFoundPage::new(false).respond(&Method::GET, "/<nope>", &accept(BROWSER), bare_404());
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/html; charset=UTF-8"
    );
    let html = body(response).await;
    assert!(html.contains("<h1>No page at this address</h1>"), "{html}");
    assert!(html.contains("<code>/&lt;nope&gt;</code>"), "{html}");
    assert!(!html.contains("<nope>"), "{html}");
    // Production: no request details, no profile link.
    assert!(
        !html.contains("Debug details") && !html.contains("/_profiler/"),
        "{html}"
    );
}

#[tokio::test]
async fn an_api_client_gets_a_problem() {
    for value in ["*/*", "application/json", "text/html;q=0"] {
        let response =
            NotFoundPage::new(true).respond(&Method::GET, "/nope", &accept(value), bare_404());
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/problem+json",
            "{value}"
        );
        let json = body(response).await;
        assert!(json.contains("\"status\":404"), "{json}");
    }
}

#[tokio::test]
async fn debug_mode_shows_the_request_and_links_its_profile() {
    let response =
        NotFoundPage::new(true).respond(&Method::POST, "/nope", &accept(BROWSER), bare_404());
    let html = body(response).await;
    assert!(html.contains("<dd>POST /nope</dd>"), "{html}");
    assert!(
        html.contains("<a href=\"/_profiler/abc123\">Open the profile of this request</a>"),
        "{html}"
    );
}

#[tokio::test]
async fn the_application_page_replaces_the_framework_one() {
    let page = NotFoundPage::new(true).with_custom("<p>Lost?</p>".to_owned());
    let response = page.respond(&Method::GET, "/nope", &accept(BROWSER), bare_404());
    assert_eq!(body(response).await, "<p>Lost?</p>");
}

#[tokio::test]
async fn a_404_with_a_body_is_left_alone() {
    let handler_404 = (StatusCode::NOT_FOUND, "no such user").into_response();
    let response =
        NotFoundPage::new(true).respond(&Method::GET, "/users/9", &accept(BROWSER), handler_404);
    assert_eq!(body(response).await, "no such user");
    let ok = Response::new(Body::empty());
    let response = NotFoundPage::new(true).respond(&Method::GET, "/", &accept(BROWSER), ok);
    assert_eq!(response.status(), StatusCode::OK);
}
