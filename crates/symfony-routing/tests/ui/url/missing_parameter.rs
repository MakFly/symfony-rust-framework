use axum::extract::Path;
use symfony_routing::{path, route};

#[route(GET, r"/books/{book<\d+>}/{page<\d+>?1}", name = "book_page")]
async fn book_page(Path((book, page)): Path<(u32, u32)>) -> String {
    format!("{book} {page}")
}

fn main() {
    let _ = path!(book_page, page = 2);
}
