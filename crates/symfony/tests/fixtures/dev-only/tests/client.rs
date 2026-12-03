use symfony::axum::Router;
use symfony::axum::http::Method;
use symfony::axum::routing::get;
use symfony::test::Client;

fn app() -> Router {
    Router::new().route("/", get(|| async { facade_dev_only::GREETING }))
}

#[symfony::test(app = app)]
async fn test_attribute_reaches_symfony_from_dev_dependencies(client: Client) {
    let response = client.request(Method::GET, "/").await;
    response.assert_response_is_successful();
    assert_eq!(response.text(), "hello");
}
