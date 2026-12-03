use symfony_routing::route;

#[route(GET, "/users/:id", name = "user_show")]
async fn show() {}

fn main() {}
