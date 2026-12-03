//! Route table, matching with requirements, 404 and 405 handling (US-2.1, DEV-SFR-6).
//!
//! Declare routes on axum handlers with [`route`], prefix an inline module
//! with [`route_prefix`], and build the table with [`routes!`]:
//!
//! ```ignore
//! #[route_prefix("/blog")]
//! mod blog {
//!     use symfony_routing::route;
//!
//!     #[route(GET, r"/posts/{id<\d+>}", name = "post_show")]
//!     pub async fn show(axum::extract::Path(id): axum::extract::Path<u32>) -> String {
//!         id.to_string()
//!     }
//! }
//!
//! let app: axum::Router = symfony_routing::routes![blog::show].into_router();
//! ```
//!
//! Routes are listed explicitly in one `routes!` call: it is the application's
//! route table, and two routes of the same name in it do not compile.
//! Matching follows Symfony: routes are tried in the listed order, a path that
//! matches no route (requirements included) is a 404, a path that matches
//! only with other methods is a 405 with an `Allow` header.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::extract::{OriginalUri, Request};
use axum::handler::Handler;
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, on};
use regex::Regex;

pub use symfony_routing_macros::{route, route_prefix};

/// One path segment of a route, produced by `#[route]` at compile time.
#[derive(Debug)]
pub enum Segment {
    /// Literal text between two slashes.
    Static(&'static str),
    /// `{name<requirement>?default}`: the requirement is a regex matched
    /// against the whole segment; a default makes a trailing segment optional.
    Param {
        name: &'static str,
        requirement: Option<&'static str>,
        default: Option<&'static str>,
    },
}

/// What `#[route]` declares about a handler.
#[derive(Debug)]
pub struct RouteInfo {
    pub name: &'static str,
    pub methods: &'static [&'static str],
    /// Full path as declared, module prefix included.
    pub path: &'static str,
    /// Module path of the handler function.
    pub handler: &'static str,
    pub segments: &'static [Segment],
    #[doc(hidden)]
    pub duplicate_error: &'static str,
}

/// Implemented by `#[route]` on the companion struct of each handler.
pub trait Route {
    const INFO: RouteInfo;
}

/// Builds the route table from handlers declared with `#[route]`.
/// Fails to compile when two listed routes share a name.
#[macro_export]
macro_rules! routes {
    ($($route:path),* $(,)?) => {{
        const _: () = $crate::__private::assert_unique_names(&[
            $(&<$route as $crate::Route>::INFO),*
        ]);
        $crate::Routes::__empty()
            $(.__route(&<$route as $crate::Route>::INFO, $route))*
    }};
}

#[doc(hidden)]
pub mod __private {
    use super::RouteInfo;

    const fn same(a: &str, b: &str) -> bool {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        let mut i = 0;
        while i < a.len() {
            if a[i] != b[i] {
                return false;
            }
            i += 1;
        }
        true
    }

    pub const fn assert_unique_names(routes: &[&RouteInfo]) {
        let mut i = 0;
        while i < routes.len() {
            let mut j = i + 1;
            while j < routes.len() {
                if same(routes[i].name, routes[j].name) {
                    panic!("{}", routes[j].duplicate_error);
                }
                j += 1;
            }
            i += 1;
        }
    }
}

/// The application's routes, in matching order. Built by [`routes!`].
pub struct Routes<S = ()> {
    entries: Vec<(&'static RouteInfo, axum::Router<S>)>,
}

impl<S: Clone + Send + Sync + 'static> Routes<S> {
    #[doc(hidden)]
    pub fn __empty() -> Self {
        Routes {
            entries: Vec::new(),
        }
    }

    #[doc(hidden)]
    pub fn __route<H, T>(mut self, info: &'static RouteInfo, handler: H) -> Self
    where
        H: Handler<T, S>,
        T: 'static,
    {
        let filter = info
            .methods
            .iter()
            .map(|m| {
                let method = Method::from_bytes(m.as_bytes()).expect("checked by #[route]");
                MethodFilter::try_from(method).expect("checked by #[route]")
            })
            .reduce(MethodFilter::or)
            .expect("#[route] requires a method");
        let router = axum::Router::new().route(&axum_path(info), on(filter, handler));
        self.entries.push((info, router));
        self
    }

    /// Declared routes, in matching order.
    pub fn infos(&self) -> impl Iterator<Item = &'static RouteInfo> + '_ {
        self.entries.iter().map(|(info, _)| *info)
    }

    /// Renders the route table like `bin/console debug:router`.
    pub fn debug_router(&self) -> String {
        render_table(self.infos())
    }

    /// Gives the handlers their state and returns a plain axum router.
    pub fn with_state(self, state: S) -> axum::Router {
        let routes = self
            .entries
            .into_iter()
            .map(|(info, router)| CompiledRoute::new(info, router.with_state(state.clone())))
            .collect();
        axum::Router::new().fallback_service(Dispatcher {
            routes: Arc::new(routes),
        })
    }
}

impl Routes<()> {
    /// Returns a plain axum router for handlers without state.
    pub fn into_router(self) -> axum::Router {
        self.with_state(())
    }
}

/// The path axum matches for a route: placeholders without requirement.
fn axum_path(info: &RouteInfo) -> String {
    let segments: Vec<String> = info
        .segments
        .iter()
        .map(|segment| match segment {
            Segment::Static(text) => (*text).to_string(),
            Segment::Param { name, .. } => format!("{{{name}}}"),
        })
        .collect();
    format!("/{}", segments.join("/"))
}

fn render_table(infos: impl Iterator<Item = &'static RouteInfo>) -> String {
    let header = ["Name", "Method", "Path", "Handler"];
    let rows: Vec<[String; 4]> = infos
        .map(|info| {
            [
                info.name.to_string(),
                info.methods.join("|"),
                info.path.to_string(),
                info.handler.to_string(),
            ]
        })
        .collect();
    let mut widths = header.map(str::len);
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.len());
        }
    }
    let rule = widths
        .iter()
        .map(|w| "-".repeat(w + 2))
        .collect::<Vec<_>>()
        .join(" ");
    let line = |cells: [&str; 4]| {
        let padded: Vec<String> = cells
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!(" {cell:width$} "))
            .collect();
        padded.join(" ").trim_end().to_string()
    };
    let mut out = vec![rule.clone(), line(header), rule.clone()];
    out.extend(
        rows.iter()
            .map(|row| line(row.each_ref().map(String::as_str))),
    );
    out.push(rule);
    out.join("\n") + "\n"
}

struct CompiledRoute {
    info: &'static RouteInfo,
    /// Requirement of each segment, anchored; `None` for static segments and
    /// placeholders without requirement.
    requirements: Vec<Option<Regex>>,
    /// Segments that must be present: the rest have defaults.
    required: usize,
    router: axum::Router,
}

impl CompiledRoute {
    fn new(info: &'static RouteInfo, router: axum::Router) -> Self {
        let requirements = info
            .segments
            .iter()
            .map(|segment| match segment {
                Segment::Param {
                    requirement: Some(req),
                    ..
                } => Some(Regex::new(&format!("^(?:{req})$")).expect("checked by #[route]")),
                _ => None,
            })
            .collect();
        let required = info
            .segments
            .iter()
            .take_while(|s| {
                !matches!(
                    s,
                    Segment::Param {
                        default: Some(_),
                        ..
                    }
                )
            })
            .count();
        CompiledRoute {
            info,
            requirements,
            required,
            router,
        }
    }

    /// Matches the request segments; on success returns the path to forward,
    /// rebuilt with defaults when optional segments were left out.
    fn matches(&self, segments: &[&str]) -> Option<Option<String>> {
        let declared = self.info.segments;
        if segments.len() < self.required || segments.len() > declared.len() {
            return None;
        }
        for (i, value) in segments.iter().enumerate() {
            let ok = match &declared[i] {
                Segment::Static(text) => text == value,
                Segment::Param { .. } => match &self.requirements[i] {
                    Some(regex) => regex.is_match(value),
                    None => !value.is_empty(),
                },
            };
            if !ok {
                return None;
            }
        }
        if segments.len() == declared.len() {
            return Some(None);
        }
        let defaults = declared[segments.len()..]
            .iter()
            .map(|segment| match segment {
                Segment::Param {
                    default: Some(default),
                    ..
                } => *default,
                _ => unreachable!("only trailing placeholders with a default are optional"),
            });
        let full: Vec<&str> = segments.iter().copied().chain(defaults).collect();
        Some(Some(format!("/{}", full.join("/"))))
    }

    fn allows(&self, method: &Method) -> bool {
        self.info.methods.iter().any(|m| {
            *m == method.as_str() || (*method == Method::HEAD && *m == Method::GET.as_str())
        })
    }
}

/// Picks the first matching route and forwards the request to its handler.
#[derive(Clone)]
struct Dispatcher {
    routes: Arc<Vec<CompiledRoute>>,
}

impl tower::Service<Request> for Dispatcher {
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, mut req: Request) -> Self::Future {
        let path = req.uri().path().to_string();
        let segments: Vec<&str> = match path.strip_prefix('/') {
            Some("") => Vec::new(),
            Some(rest) => rest.split('/').collect(),
            None => vec![path.as_str()],
        };
        let mut allowed: Vec<&'static str> = Vec::new();
        for route in self.routes.iter() {
            let Some(rewrite) = route.matches(&segments) else {
                continue;
            };
            if !route.allows(req.method()) {
                for method in route.info.methods {
                    if !allowed.contains(method) {
                        allowed.push(method);
                    }
                }
                continue;
            }
            if let Some(new_path) = rewrite {
                let original = req.uri().clone();
                req.extensions_mut()
                    .get_or_insert_with(|| OriginalUri(original.clone()));
                let path_and_query = match original.query() {
                    Some(query) => format!("{new_path}?{query}"),
                    None => new_path,
                };
                let mut parts = original.into_parts();
                parts.path_and_query =
                    Some(path_and_query.parse().expect("built from a valid path"));
                *req.uri_mut() = Uri::from_parts(parts).expect("built from a valid uri");
            }
            let mut router = route.router.clone();
            return Box::pin(async move { tower::Service::call(&mut router, req).await });
        }
        let response = if allowed.is_empty() {
            StatusCode::NOT_FOUND.into_response()
        } else {
            let allow = HeaderValue::from_str(&allowed.join(", ")).expect("method names");
            (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, allow)]).into_response()
        };
        Box::pin(async move { Ok(response) })
    }
}
