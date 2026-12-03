fn secured_app() -> axum::Router {
    axum::Router::new()
}

fn public_app() -> axum::Router {
    axum::Router::new()
}

#[symfony_test::test(app = secured_app, app = public_app)]
async fn twice(client: symfony_test::Client) {}

fn main() {}
