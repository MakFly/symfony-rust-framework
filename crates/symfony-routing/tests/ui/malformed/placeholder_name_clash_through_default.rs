use symfony_routing::{Routes, route, routes};

#[route(GET, r"/posts/{id<\d+>}/{page<\d+>?1}", name = "post_pages")]
async fn pages() {}

#[route(GET, "/posts/{slug}", name = "post_by_slug")]
async fn by_slug() {}

fn main() {
    let _: Routes = routes![pages, by_slug];
}
