use symfony_routing::{Routes, route, routes};

#[route(GET, r"/posts/{id<\d+>}", name = "post_show")]
async fn show() {}

fn main() {
    let _: Routes = routes![show, show];
}
