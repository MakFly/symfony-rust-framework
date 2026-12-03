use symfony_routing::{Routes, route, routes};

mod blog {
    use symfony_routing::route;

    #[route(GET, r"/blog/{id<\d+>}", name = "post_show")]
    pub async fn show() {}
}

#[route(GET, r"/posts/{id<\d+>}", name = "post_show")]
async fn show() {}

fn main() {
    let _: Routes = routes![blog::show, show];
}
