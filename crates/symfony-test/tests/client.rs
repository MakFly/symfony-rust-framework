//! US-10.1 (DEV-SFR-57): `#[symfony_test::test]`, the in-memory client and
//! the Symfony-named assertions.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Redirect};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use symfony_test::Client;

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
