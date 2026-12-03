use symfony_routing::{Routes, route, routes};

#[route(GET, r"/posts/{id<\d+>}", name = "post_by_id")]
async fn by_id() {}

#[route(GET, "/posts/{slug}", name = "post_by_slug")]
async fn by_slug() {}

fn main() {
    let _: Routes = routes![by_id, by_slug];
}
