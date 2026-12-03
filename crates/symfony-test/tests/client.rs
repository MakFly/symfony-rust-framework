//! US-10.1 (DEV-SFR-57): `#[symfony_test::test]`, the in-memory client and
//! the Symfony-named assertions.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::State;
use axum::http::{
    HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, Version, header,
};
use axum::response::{IntoResponse, Redirect};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use hyper::body::{Body as HttpBody, Frame};
use serde_json::{Value, json};
use symfony_test::{Client, ClientError};

#[derive(Clone)]
struct Tag(&'static str);

/// Bodies the client cannot finish reading.
enum Stream {
    /// Never yields a frame and never ends, like a stalled upload.
    Endless,
    /// Fails on the first frame.
    Broken,
}

impl HttpBody for Stream {
    type Data = axum::body::Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match *self {
            Stream::Endless => Poll::Pending,
            Stream::Broken => Poll::Ready(Some(Err(std::io::Error::other("stream cut")))),
        }
    }
}

/// Built anew for every test: the counter lives in this call's state only.
fn app() -> Router {
    Router::new()
        .route("/", get(|| async { "home" }))
        .route("/old", get(|| async { Redirect::to("/new") }))
        .route("/new", get(|| async { "new" }))
        .route("/form", post(|| async { Redirect::to("done") }))
        .route(
            "/done",
            get(|| async { "done with GET" }).post(|| async { "done with POST" }),
        )
        .route("/keep", post(|| async { Redirect::temporary("/done") }))
        .route("/loop", get(|| async { Redirect::to("/loop") }))
        .route(
            "/sso",
            get(|| async { Redirect::to("https://idp.example/login") }),
        )
        .route(
            "/same-host",
            get(|| async { Redirect::to("http://localhost/new") }),
        )
        .route("/login", get(|| async { "local login" }))
        .route(
            "/not-modified",
            get(|| async { (StatusCode::NOT_MODIFIED, [(header::LOCATION, "/new")]) }),
        )
        .route("/no-location", get(|| async { StatusCode::FOUND }))
        .route(
            "/host-redirect",
            get(|| async { Redirect::to("https://app.test/new") }),
        )
        .route(
            "/malformed",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "/reset?token=SE CRET")],
                )
            }),
        )
        .route(
            "/token",
            get(|| async {
                let mut key = HeaderValue::from_static("SECRET");
                key.set_sensitive(true);
                (
                    StatusCode::UNAUTHORIZED,
                    [(HeaderName::from_static("x-api-key"), key)],
                    Json(json!({
                        "user": "ada",
                        "access_token": "SECRET",
                        "nested": [{ "Password": "SECRET" }],
                    })),
                )
            }),
        )
        .route("/upload", post(|| async { StatusCode::PAYLOAD_TOO_LARGE }))
        .route(
            "/broken",
            get(|| async { axum::body::Body::new(Stream::Broken) }),
        )
        .route(
            "/whoami",
            get(
                |version: Version, Extension(Tag(tag)): Extension<Tag>| async move {
                    format!("{version:?} {tag}")
                },
            ),
        )
        .route(
            "/leak",
            get(|| async {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    [
                        (header::SET_COOKIE, "session=SECRET"),
                        (header::AUTHORIZATION, "Bearer SECRET"),
                        (header::LOCATION, "/reset?token=SECRET"),
                    ],
                    format!("{}SECRET", "a".repeat(300)),
                )
            }),
        )
        .route(
            "/api/echo",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                let accept = headers[header::ACCEPT].to_str().unwrap().to_owned();
                Json(json!({ "received": body, "accept": accept }))
            }),
        )
        .route(
            "/counter",
            get(|State(count): State<Arc<AtomicUsize>>| async move {
                count.load(Ordering::SeqCst).to_string()
            })
            .post(|State(count): State<Arc<AtomicUsize>>| async move {
                count.fetch_add(1, Ordering::SeqCst);
                StatusCode::NO_CONTENT.into_response()
            }),
        )
        .with_state(Arc::new(AtomicUsize::new(0)))
}

// Criterion 1: request, json, redirects followed on demand.

#[symfony_test::test(app = app)]
async fn request_sends_a_request_without_a_server(client: Client) {
    let response = client.request(Method::GET, "/").await;
    response.assert_response_is_successful();
    assert_eq!(response.text(), "home");
}

#[symfony_test::test(app = app)]
async fn json_sends_a_json_body_and_reads_json_back(client: Client) {
    client
        .json(
            Method::POST,
            "/api/echo",
            &json!({ "name": "Ada", "tags": ["x"] }),
        )
        .await
        .assert_response_is_successful()
        .assert_json_path("/received/name", "Ada")
        .assert_json_path("/received/tags/0", "x")
        .assert_json_path("/accept", "application/json");
}

#[symfony_test::test(app = app)]
async fn redirects_are_not_followed_by_default(client: Client) {
    client
        .request(Method::GET, "/old")
        .await
        .assert_response_redirects(Some("/new"), Some(303));
}

#[symfony_test::test(app = app)]
async fn redirects_are_followed_on_demand(mut client: Client) {
    client.follow_redirects(true);
    let response = client.request(Method::GET, "/old").await;
    response.assert_response_status_code_same(200);
    assert_eq!(response.text(), "new");

    // A relative Location after a POST becomes a GET, like Symfony.
    let response = client.request(Method::POST, "/form").await;
    assert_eq!(response.text(), "done with GET");

    // 307 keeps the method.
    let response = client.request(Method::POST, "/keep").await;
    assert_eq!(response.text(), "done with POST");
}

#[symfony_test::test(app = app)]
#[should_panic(expected = "The maximum number (20) of redirections was reached.")]
async fn a_redirect_loop_fails_the_test(mut client: Client) {
    client.follow_redirects(true);
    client.request(Method::GET, "/loop").await;
}

#[symfony_test::test(app = app)]
async fn send_keeps_the_http_version_and_extensions(client: Client) {
    let mut request = Request::get("/whoami")
        .version(Version::HTTP_2)
        .body(axum::body::Body::empty())
        .unwrap();
    request.extensions_mut().insert(Tag("ada"));
    let response = client.send(request).await;
    assert_eq!(response.text(), "HTTP/2.0 ada");
}

#[symfony_test::test(app = app)]
async fn a_redirect_to_another_host_is_returned_not_replayed(mut client: Client) {
    client.follow_redirects(true);
    // Same host: followed.
    let response = client.request(Method::GET, "/same-host").await;
    assert_eq!(response.text(), "new");
    // Another host: the local /login (and the Authorization header) is never
    // reached, the redirect comes back as is.
    let request = Request::get("/sso")
        .header(header::AUTHORIZATION, "Bearer SECRET")
        .body(axum::body::Body::empty())
        .unwrap();
    client
        .send(request)
        .await
        .assert_response_redirects(Some("https://idp.example/login"), Some(303));
}

#[symfony_test::test(app = app)]
async fn the_request_body_streams_when_redirects_are_not_followed(client: Client) {
    let request = Request::post("/upload")
        .body(axum::body::Body::new(Stream::Endless))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), client.send(request))
        .await
        .expect("the handler answers before the body ends")
        .assert_response_status_code_same(413);
}

#[symfony_test::test(app = app)]
async fn try_send_returns_body_read_errors(client: Client) {
    let request = Request::get("/broken")
        .body(axum::body::Body::empty())
        .unwrap();
    let error = client.try_send(request).await.unwrap_err();
    assert!(matches!(error, ClientError::ResponseBody(_)), "{error}");
    assert!(error.to_string().contains("stream cut"), "{error}");
}

/// Stands in for a facade crate that re-exports `symfony_test` under its own
/// path and records that the generated code went through it.
///
/// Its `Client` is its own type: generated code that built a
/// `::symfony_test::Client` instead would not compile against
/// `client: facade::Client`.
mod facade {
    use std::sync::atomic::{AtomicBool, Ordering};

    pub struct Client(pub symfony_test::Client);

    impl Client {
        pub fn new(app: axum::Router) -> Self {
            Self(symfony_test::Client::new(app))
        }
    }

    pub static USED: AtomicBool = AtomicBool::new(false);

    pub mod __private {
        pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
            super::USED.store(true, super::Ordering::SeqCst);
            symfony_test::__private::block_on(future)
        }
    }
}

#[symfony_test::test(app = app, crate = crate::facade)]
async fn the_crate_argument_routes_generated_code_through_a_facade(client: facade::Client) {
    assert!(facade::USED.load(Ordering::SeqCst));
    client
        .0
        .request(Method::GET, "/")
        .await
        .assert_response_is_successful();
}

#[symfony_test::test(app = app)]
async fn a_304_is_not_followed(mut client: Client) {
    client.follow_redirects(true);
    client
        .request(Method::GET, "/not-modified")
        .await
        .assert_response_status_code_same(304);
}

#[symfony_test::test(app = app)]
async fn the_host_header_names_the_current_host(mut client: Client) {
    client.follow_redirects(true);
    let request = Request::get("/host-redirect")
        .header(header::HOST, "app.test")
        .body(axum::body::Body::empty())
        .unwrap();
    assert_eq!(client.send(request).await.text(), "new");
}

#[symfony_test::test(app = app)]
async fn a_malformed_location_is_returned_not_followed(mut client: Client) {
    client.follow_redirects(true);
    let response = client.request(Method::GET, "/malformed").await;
    response.assert_response_status_code_same(302);
    assert!(!format!("{response:?}").contains("SE CRET"));
}

// Criterion 2: Symfony assertion names, plus assert_json_path. Each one
// passes on a matching response (tests above) and fails on a wrong one.

#[symfony_test::test(app = app)]
#[should_panic(expected = "Failed asserting that the Response is successful.")]
async fn assert_response_is_successful_fails_on_404(client: Client) {
    client
        .request(Method::GET, "/missing")
        .await
        .assert_response_is_successful();
}

#[symfony_test::test(app = app)]
#[should_panic(expected = "Failed asserting that the Response status code is 201.")]
async fn assert_response_status_code_same_fails_on_another_code(client: Client) {
    client
        .request(Method::GET, "/")
        .await
        .assert_response_status_code_same(201);
}

#[symfony_test::test(app = app)]
#[should_panic(expected = "Failed asserting that the Response is redirected to \"/elsewhere\".")]
async fn assert_response_redirects_fails_on_another_location(client: Client) {
    client
        .request(Method::GET, "/old")
        .await
        .assert_response_redirects(None, None)
        .assert_response_redirects(Some("/elsewhere"), None);
}

#[symfony_test::test(app = app)]
#[should_panic(expected = "Failed asserting that the Response is redirected.")]
async fn assert_response_redirects_fails_on_a_success(client: Client) {
    client
        .request(Method::GET, "/")
        .await
        .assert_response_redirects(None, None);
}

#[symfony_test::test(app = app)]
async fn assert_response_redirects_fails_on_304_or_a_missing_location(client: Client) {
    for uri in ["/not-modified", "/no-location"] {
        let response = client.request(Method::GET, uri).await;
        let panic = catch_unwind(AssertUnwindSafe(|| {
            response.assert_response_redirects(None, None);
        }))
        .expect_err(uri);
        let message = panic.downcast_ref::<String>().unwrap();
        assert!(
            message.starts_with("Failed asserting that the Response is redirected."),
            "{uri}: {message}"
        );
    }
}

#[symfony_test::test(app = app)]
#[should_panic(
    expected = "Failed asserting that the JSON path \"/received/name\" is \"Bob\", got \"Ada\"."
)]
async fn assert_json_path_fails_on_another_value(client: Client) {
    client
        .json(Method::POST, "/api/echo", &json!({ "name": "Ada" }))
        .await
        .assert_json_path("/received/name", "Bob");
}

#[symfony_test::test(app = app)]
#[should_panic(expected = "Failed asserting that the JSON path \"/received/age\" exists.")]
async fn assert_json_path_fails_on_a_missing_path(client: Client) {
    client
        .json(Method::POST, "/api/echo", &json!({ "name": "Ada" }))
        .await
        .assert_json_path("/received/age", 3);
}

// Criterion 3: each test boots its own application. Both tests bump the
// counter once and expect to read 1; with shared state, whichever runs second
// (or interleaves) would read 2.

#[symfony_test::test(app = app)]
async fn each_test_gets_its_own_app_first(client: Client) {
    bump_and_read_once(&client).await;
}

#[symfony_test::test(app = app)]
async fn each_test_gets_its_own_app_second(client: Client) {
    bump_and_read_once(&client).await;
}

async fn bump_and_read_once(client: &Client) {
    client
        .request(Method::POST, "/counter")
        .await
        .assert_response_status_code_same(204);
    let response = client.request(Method::GET, "/counter").await;
    assert_eq!(response.text(), "1");
}

#[symfony_test::test(app = app)]
async fn failure_messages_and_debug_hide_credentials_and_long_bodies(client: Client) {
    let response = client.request(Method::GET, "/leak").await;
    let panic = catch_unwind(AssertUnwindSafe(|| {
        response.assert_response_is_successful();
    }))
    .expect_err("a 500 is not successful");
    let message = panic.downcast_ref::<String>().unwrap();
    assert!(message.contains("HTTP 500"), "{message}");
    assert!(message.contains("Location: /reset?[redacted]"), "{message}");
    assert!(message.contains("(306 bytes, truncated)"), "{message}");
    assert!(!message.contains("SECRET"), "{message}");

    let debug = format!("{response:?}");
    assert!(debug.contains("set-cookie: [redacted]"), "{debug}");
    assert!(debug.contains("authorization: [redacted]"), "{debug}");
    assert!(!debug.contains("SECRET"), "{debug}");
}

#[symfony_test::test(app = app)]
async fn short_json_bodies_hide_sensitive_keys(client: Client) {
    let response = client.request(Method::GET, "/token").await;
    let panic = catch_unwind(AssertUnwindSafe(|| {
        response.assert_response_is_successful();
    }))
    .expect_err("a 401 is not successful");
    let message = panic.downcast_ref::<String>().unwrap();
    assert!(message.contains(r#""user":"ada""#), "{message}");
    assert!(
        message.contains(r#""access_token":"[redacted]""#),
        "{message}"
    );
    assert!(message.contains(r#""Password":"[redacted]""#), "{message}");
    assert!(!message.contains("SECRET"), "{message}");
    let debug = format!("{response:?}");
    assert!(
        debug.contains(r#"\"access_token\":\"[redacted]\""#),
        "{debug}"
    );
}

#[symfony_test::test(app = app)]
async fn debug_hides_headers_marked_sensitive(client: Client) {
    let response = client.request(Method::GET, "/token").await;
    let debug = format!("{response:?}");
    assert!(debug.contains("x-api-key: [redacted]"), "{debug}");
}
