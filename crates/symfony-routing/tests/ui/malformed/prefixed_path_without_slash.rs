use symfony_routing::route_prefix;

#[route_prefix("/api")]
mod api {
    use symfony_routing::route;

    #[route(GET, "users", name = "api_users")]
    pub async fn users() {}
}

fn main() {}
