//! US-2.1 acceptance tests: declaring, matching and listing routes.

use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{Request, StatusCode, header};
use symfony_routing::{Route, Routes, Segment, route, route_prefix, routes};
use tower::ServiceExt;

#[route(GET, "/", name = "home")]
async fn home() -> &'static str {
    "home"
}

#[route_prefix("/blog")]
mod blog {
    use axum::extract::{OriginalUri, Path};
    use symfony_routing::{route, route_prefix};

    #[route(GET, r"/posts/{id<\d+>}", name = "post_show")]
    pub async fn show(Path(id): Path<u32>) -> String {
        format!("post {id}")
    }

    #[route([GET, POST], r"/{page<\d+>?1}", name = "blog_index")]
    pub async fn index(Path(page): Path<u32>, OriginalUri(uri): OriginalUri) -> String {
        format!("page {page} of {uri}")
    }

    #[route_prefix("/admin")]
    pub mod admin {
        use symfony_routing::route;

        #[route(DELETE, r"/posts/{id<\d+>}", name = "admin_post_delete")]
        pub async fn delete() -> &'static str {
            "deleted"
        }
    }
}

#[route(PUT, "/counter", name = "counter")]
async fn counter(State(start): State<u32>) -> String {
    start.to_string()
}

#[route(GET, r"/archive/{year<\d{4}>}/{slug<[^/]+>}", name = "archive")]
async fn archive() -> &'static str {
    "archive"
}

fn app() -> axum::Router {
    routes![home, blog::show, blog::index, blog::admin::delete].into_router()
}

async fn send(app: axum::Router, method: &str, uri: &str) -> (StatusCode, Option<String>, String) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let allow = response
        .headers()
        .get(header::ALLOW)
        .map(|v| v.to_str().unwrap().to_string());
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, allow, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn attribute_accepts_method_path_name_requirements_defaults_and_module_prefix() {
    let info = <blog::show as Route>::INFO;
    assert_eq!(info.name, "post_show");
    assert_eq!(info.methods, ["GET"]);
    assert_eq!(info.path, r"/blog/posts/{id<\d+>}");
    assert!(matches!(
        info.segments,
        [
            Segment::Static("blog"),
            Segment::Static("posts"),
            Segment::Param {
                name: "id",
                requirement: Some(r"\d+"),
                default: None
            },
        ]
    ));
    assert_eq!(<blog::index as Route>::INFO.methods, ["GET", "POST"]);
    assert_eq!(
        <blog::admin::delete as Route>::INFO.path,
        r"/blog/admin/posts/{id<\d+>}"
    );

    assert_eq!(send(app(), "GET", "/").await.2, "home");
    assert_eq!(send(app(), "GET", "/blog/posts/42").await.2, "post 42");
    assert_eq!(
        send(app(), "DELETE", "/blog/admin/posts/7").await.2,
        "deleted"
    );
    assert_eq!(send(app(), "POST", "/blog/3").await.2, "page 3 of /blog/3");
    // The default fills the missing segment; the handler still sees the URI it was sent.
    assert_eq!(
        send(app(), "GET", "/blog?sort=asc").await.2,
        "page 1 of /blog?sort=asc"
    );

    let with_state = routes![counter].with_state(41_u32);
    assert_eq!(send(with_state, "PUT", "/counter").await.2, "41");
}

#[tokio::test]
async fn url_breaking_requirements_is_404_and_wrong_method_is_405_with_allow() {
    let (status, _, _) = send(app(), "GET", "/blog/posts/abc").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = send(app(), "GET", "/nowhere").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let archive = || routes![archive].into_router();
    assert_eq!(
        send(archive(), "GET", "/archive/2026/hello").await.0,
        StatusCode::OK
    );
    assert_eq!(
        send(archive(), "GET", "/archive/26/hello").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(archive(), "GET", "/archive/2026/a/b").await.0,
        StatusCode::NOT_FOUND
    );

    let (status, allow, _) = send(app(), "POST", "/blog/posts/42").await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(allow.as_deref(), Some("GET"));

    let (status, allow, _) = send(app(), "DELETE", "/blog/2").await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(allow.as_deref(), Some("GET, POST"));

    // HEAD is served by GET routes, as in Symfony and axum.
    let (status, _, _) = send(app(), "HEAD", "/blog/posts/42").await;
    assert_eq!(status, StatusCode::OK);
}

#[test]
fn debug_router_lists_name_methods_path_and_handler() {
    let routes: Routes = routes![home, blog::show, blog::index, blog::admin::delete];
    let table = routes.debug_router();
    let expected = r"
------------------- ---------- ----------------------------- ------------------------------
 Name                Method     Path                          Handler
------------------- ---------- ----------------------------- ------------------------------
 home                GET        /                             routing::home
 post_show           GET        /blog/posts/{id<\d+>}         routing::blog::show
 blog_index          GET|POST   /blog/{page<\d+>?1}           routing::blog::index
 admin_post_delete   DELETE     /blog/admin/posts/{id<\d+>}   routing::blog::admin::delete
------------------- ---------- ----------------------------- ------------------------------
";
    assert_eq!(table, &expected[1..]);
}

#[test]
fn duplicate_route_names_do_not_compile() {
    trybuild::TestCases::new().compile_fail("tests/ui/*.rs");
}
