fn app() -> axum::Router {
    axum::Router::new()
}

#[symfony_test::test(app = app)]
async fn no_client() {}

#[symfony_test::test(app = app)]
async fn two_clients(first: symfony_test::Client, second: symfony_test::Client) {}

fn main() {}
