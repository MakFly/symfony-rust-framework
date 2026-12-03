//! US-2.2 acceptance tests: generating URLs from the handler with `path!` and `url!`.

use axum::body::{Body, to_bytes};
use axum::extract::Path;
use axum::http::{Request, StatusCode};
use symfony_routing::{UrlContext, path, route, route_prefix, routes, url};
use tower::ServiceExt;

#[route_prefix("/blog")]
mod blog {
    use axum::extract::Path;
    use symfony_routing::route;

    #[route(GET, r"/posts/{id<\d+>}", name = "post_show")]
    pub async fn show(Path(id): Path<u32>) -> String {
        format!("post {id}")
    }

    #[route(GET, r"/{category}/{page<\d+>?1}", name = "blog_index")]
    pub async fn index(Path((category, page)): Path<(String, u32)>) -> String {
        format!("{category} page {page}")
    }
}

struct Post {
    id: u32,
    slug: String,
}

async fn get(app: axum::Router, uri: &str) -> (StatusCode, String) {
    let request = Request::get(uri).body(Body::empty()).unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn path_returns_the_relative_path_and_url_the_absolute_url_with_the_configured_host() {
    let post = Post {
        id: 42,
        slug: "news".to_string(),
    };
    let generated = path!(blog::show, id = post.id);
    assert_eq!(generated, "/blog/posts/42");
    let app = routes![blog::show, blog::index].into_router();
    assert_eq!(get(app, &generated).await.1, "post 42");

    let context = UrlContext::parse("https://example.com").unwrap();
    assert_eq!(
        url!(context, blog::show, id = post.id),
        "https://example.com/blog/posts/42"
    );
    assert_eq!(
        url!(context, blog::index, category = &post.slug, page = 3),
        "https://example.com/blog/news/3"
    );
    let local = UrlContext::parse("http://localhost:8080/").unwrap();
    assert_eq!(
        url!(&local, blog::show, id = 7),
        "http://localhost:8080/blog/posts/7"
    );
    // The scheme's own port is left out, as browsers do.
    let default_port = UrlContext::parse("https://example.com:443").unwrap();
    assert_eq!(default_port, context);
}

#[test]
fn url_context_refuses_a_base_without_http_scheme_or_with_a_path() {
    for base in [
        "example.com",
        "ftp://example.com",
        "https://example.com/app",
        "https://user@example.com",
        "https://example.com:99999",
    ] {
        assert!(UrlContext::parse(base).is_err(), "{base}");
    }
}

#[tokio::test]
async fn parameters_with_defaults_are_optional_and_omitted_when_equal_to_the_default() {
    assert_eq!(path!(blog::index, category = "news"), "/blog/news");
    assert_eq!(
        path!(blog::index, category = "news", page = 1),
        "/blog/news"
    );
    let generated = path!(blog::index, category = "news", page = 2);
    assert_eq!(generated, "/blog/news/2");
    let app = || routes![blog::show, blog::index].into_router();
    assert_eq!(get(app(), &generated).await.1, "news page 2");
    assert_eq!(get(app(), "/blog/news").await.1, "news page 1");
}

#[tokio::test]
async fn values_are_percent_encoded_per_segment() {
    let generated = path!(blog::index, category = "b c?#é");
    assert_eq!(generated, "/blog/b%20c%3F%23%C3%A9");
    let app = routes![blog::show, blog::index].into_router();
    assert_eq!(get(app, &generated).await.1, "b c?#é page 1");
    assert_eq!(path!(blog::index, category = "a/b"), "/blog/a%2Fb");
    assert_eq!(path!(blog::index, category = ".."), "/blog/%2E%2E");
}

#[route(GET, "/files/{name}", name = "file")]
async fn file() -> &'static str {
    "file"
}

#[tokio::test]
async fn placeholder_the_handler_does_not_extract_takes_any_display_value() {
    // `file` is also a prelude macro: name the handler with its path.
    assert_eq!(path!(self::file, name = 'x'), "/files/x");
    let generated = path!(self::file, name = 3.5);
    assert_eq!(generated, "/files/3.5");
    assert_eq!(get(routes![file].into_router(), &generated).await.1, "file");
}

/// Declares the same handler, link included, under the given route path.
macro_rules! versioned {
    ($module:ident, $path:literal, $name:literal) => {
        mod $module {
            use axum::extract::Path;
            use symfony_routing::{path, route};

            #[route(GET, $path, name = $name)]
            pub async fn show(Path(id): Path<u32>) -> String {
                format!("post {id}")
            }

            pub fn link() -> String {
                path!(show, id = 5)
            }
        }
    };
}

versioned!(before, "/posts/{id}", "post_before");
versioned!(after, "/articles/{id}/read", "post_after");

#[tokio::test]
async fn changing_the_route_path_updates_every_generated_url() {
    // Same `link()` source in both modules: only the route path differs.
    assert_eq!(before::link(), "/posts/5");
    assert_eq!(after::link(), "/articles/5/read");
    let app = routes![before::show, after::show].into_router();
    assert_eq!(get(app.clone(), &before::link()).await.1, "post 5");
    assert_eq!(get(app, &after::link()).await.1, "post 5");
}

#[test]
fn missing_unknown_or_mistyped_parameter_does_not_compile() {
    trybuild::TestCases::new().compile_fail("tests/ui/url/*.rs");
}

#[test]
fn url_context_error_never_shows_user_info() {
    let error = UrlContext::parse("https://user:password@example.com").unwrap_err();
    let shown = format!("{error} {error:?}");
    assert!(!shown.contains("password"), "{shown}");
}

#[route(GET, "/maps/{key}", name = "map")]
async fn map(Path(params): Path<std::collections::HashMap<String, String>>) -> String {
    params["key"].clone()
}

#[tokio::test]
async fn handler_extracting_a_type_without_display_compiles_as_before() {
    assert_eq!(get(routes![map].into_router(), "/maps/k").await.1, "k");
}

#[route(GET, "/kinds/{type}", name = "kind")]
async fn kind() -> &'static str {
    "kind"
}

#[tokio::test]
async fn placeholder_named_like_a_keyword_takes_a_raw_identifier() {
    let generated = path!(kind, r#type = "news");
    assert_eq!(generated, "/kinds/news");
    assert_eq!(get(routes![kind].into_router(), &generated).await.1, "kind");
}

#[test]
fn handler_imported_inside_a_function_resolves_as_written() {
    use crate::blog::show;
    assert_eq!(path!(show, id = 42), "/blog/posts/42");
}

#[test]
fn temporary_argument_lives_until_the_path_is_built() {
    assert_eq!(
        path!(blog::index, category = format!("news{}", 42)),
        "/blog/news42"
    );
}
