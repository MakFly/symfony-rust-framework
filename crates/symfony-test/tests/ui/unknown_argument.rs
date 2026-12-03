fn app() -> axum::Router {
    axum::Router::new()
}

#[symfony_test::test(app = app, kernel = app)]
async fn unknown(client: symfony_test::Client) {}

fn main() {}
