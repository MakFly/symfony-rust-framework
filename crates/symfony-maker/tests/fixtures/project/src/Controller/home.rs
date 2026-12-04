use symfony::routing::route;

#[route(GET, "/", name = "home")]
pub async fn index() -> &'static str {
    "home"
}
