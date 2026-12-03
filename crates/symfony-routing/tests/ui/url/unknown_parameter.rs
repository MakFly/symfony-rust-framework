use axum::extract::Path;
use symfony_routing::{path, route};

#[route(GET, r"/posts/{id<\d+>}", name = "post_show")]
async fn show(Path(id): Path<u32>) -> String {
    id.to_string()
}

fn main() {
    let _ = path!(show, id = 1, sort = "asc");
}
