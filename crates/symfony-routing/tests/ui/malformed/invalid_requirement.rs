use symfony_routing::route;

#[route(GET, r"/posts/{id<\d+(>}", name = "post_show")]
async fn show() {}

fn main() {}
