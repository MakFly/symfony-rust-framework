use symfony_routing::{Routes, routes};

mod v1 {
    use symfony_routing::route;

    #[route(GET, "/show", name = "show")]
    pub async fn show() {}
}

mod v2 {
    use symfony_routing::route;

    #[route(GET, "/show", name = "show")]
    pub async fn show() {}
}

fn main() {
    let v1: Routes = routes![v1::show];
    let v2: Routes = routes![v2::show];
    let _ = axum::Router::new()
        .nest("/v1", v1.into_router())
        .nest("/v2", v2.into_router());
}
