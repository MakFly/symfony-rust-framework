fn app() -> axum::Router {
    axum::Router::new()
}

#[symfony_test::test(app = app)]
fn not_async(client: symfony_test::Client) {}

fn main() {}
