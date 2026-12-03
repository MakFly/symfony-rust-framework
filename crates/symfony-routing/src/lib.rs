//! Route table, matching with requirements, 404 and 405 handling (US-2.1,
//! DEV-SFR-6); URL generation from the handler with [`path!`] and [`url!`]
//! (US-2.2, DEV-SFR-7).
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
//! Routes are listed explicitly in a `routes!` call. Two routes of the same
//! name in one crate do not compile, whether or not they share a table.
//! Each declared path is an axum route, so axum picks the path (a static
//! segment wins over a placeholder) and the application keeps its own
//! fallback, routes and middleware. Routes declared on the same path are tried
//! in the listed order, as in Symfony: when the requirements reject the
//! request it is a 404, when only the method differs it is a 405 with an
//! `Allow` header. Requirements see the decoded value the handler receives.
//!
//! # URL generation
//!
//! [`path!`] and [`url!`] take the handler, not the route name, so renaming
//! or moving a route updates every link and a link to a removed handler does
//! not compile:
//!
//! ```ignore
//! let path = symfony_routing::path!(blog::show, id = post.id); // "/blog/posts/42"
//! let context = symfony_routing::UrlContext::parse("https://example.com")?;
//! let url = symfony_routing::url!(context, blog::show, id = post.id);
//! ```
//!
//! Parameters are checked at compile time: a missing placeholder or an
//! unknown name is a compile error. A placeholder's Rust type is the one the
//! handler extracts it as, read from its `Path<T>` argument (`Path<u32>` for
//! one placeholder, `Path<(u32, String)>` for several, in path order): a
//! value of another type does not compile. `String` placeholders take any
//! `&str`. When the handler does not show the type (no `Path` argument, or a
//! `Path<SomeStruct>`), the placeholder takes any `Display` value.
//! Requirements are not checked again at generation time.
//!
//! A placeholder with a default may be omitted; trailing placeholders equal
//! to their default are left out of the path, as in Symfony. Each value is
//! percent-encoded as one path segment. Parameters that are not
//! placeholders do not compile: there is no query string generation, append
//! it to the generated path. A placeholder named like a keyword takes a raw
//! identifier: `path!(kind, r#type = "news")`. The handler path resolves as
//! written; a handler named like a prelude macro (`file`, `line`) is
//! ambiguous alone and needs a qualified path such as `self::file`. Generation works inside the crate that declares
//! the routes (the route's macro is `pub(crate)` at most).

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use axum::extract::{FromRequestParts, MatchedPath, RawPathParams, Request};
use axum::handler::Handler;
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter, on};
use regex::Regex;

pub use symfony_routing_macros::{route, route_prefix};

#[doc(hidden)]
pub use symfony_routing_macros::__generate_path;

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
    #[doc(hidden)]
    pub placeholder_conflict_error: &'static str,
}

/// The route that served a request and its parameters: Symfony's `_route`
/// and `_route_params` attributes. In the request's extensions, so a handler
/// can extract it with `Extension<MatchedRoute>`, and in the response's.
/// Built once per routed request; clones share it.
#[derive(Debug, Clone)]
pub struct MatchedRoute(Arc<Matched>);

#[derive(Debug)]
struct Matched {
    info: &'static RouteInfo,
    params: Vec<(&'static str, String)>,
}

impl MatchedRoute {
    /// The route's name.
    pub fn name(&self) -> &'static str {
        self.0.info.name
    }

    /// What `#[route]` declares about the route.
    pub fn info(&self) -> &'static RouteInfo {
        self.0.info
    }

    /// Each placeholder of the route, in path order, as the handler receives
    /// it (decoded), or its default when the path left it out.
    pub fn params(&self) -> &[(&'static str, String)] {
        &self.0.params
    }

    fn new(info: &'static RouteInfo, captured: Option<&RawPathParams>) -> Self {
        let params = info
            .segments
            .iter()
            .filter_map(|segment| match segment {
                Segment::Param { name, default, .. } => {
                    let value = captured
                        .and_then(|params| params.iter().find(|(n, _)| n == name))
                        .map(|(_, value)| value)
                        .or(*default)?;
                    Some((*name, value.to_owned()))
                }
                Segment::Static(_) => None,
            })
            .collect();
        Self(Arc::new(Matched { info, params }))
    }
}

/// Learns the [`MatchedRoute`] of a request before its handler runs, so
/// a layer outside the router knows the route even when the handler
/// panics and no response carries it. Put one in the request's extensions;
/// the router fills it. Clones share the slot.
#[derive(Debug, Clone, Default)]
pub struct RouteRecorder(Arc<OnceLock<MatchedRoute>>);

impl RouteRecorder {
    /// The route the router matched, if it matched one.
    pub fn get(&self) -> Option<&MatchedRoute> {
        self.0.get()
    }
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

/// The path of a route, from its handler: `path!(blog::show, id = 42)`
/// returns `"/blog/posts/42"`. See the [crate docs](crate#url-generation).
#[macro_export]
macro_rules! path {
    ($($route:ident)::+ $(, $($args:tt)*)?) => {
        $($route)::+!([$($route)::+] $($($args)*)?)
    };
}

/// The absolute URL of a route, from a [`UrlContext`] and its handler:
/// `url!(context, blog::show, id = 42)` returns
/// `"https://example.com/blog/posts/42"`.
#[macro_export]
macro_rules! url {
    ($context:expr, $($route:ident)::+ $(, $($args:tt)*)?) => {
        $crate::UrlContext::url(&$context, &$crate::path!($($route)::+ $(, $($args)*)?))
    };
}

/// Scheme, host and port that [`url!`] puts before a generated path, like
/// Symfony's `framework.router.default_uri`. Build it once from
/// configuration and pass it in, or keep it in the router state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlContext {
    /// `https://example.com` or `http://localhost:8080`, without trailing slash.
    base: String,
}

/// A base URI that [`UrlContext::parse`] refuses, with the reason.
#[derive(Debug, PartialEq, Eq)]
pub struct InvalidUrlContext(String);

impl std::fmt::Display for InvalidUrlContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidUrlContext {}

impl UrlContext {
    /// Parses `scheme://host[:port]` (an `http` or `https` scheme, no path,
    /// query or user info). The default port of the scheme is dropped.
    pub fn parse(base: &str) -> Result<Self, InvalidUrlContext> {
        // The URI itself is left out of the error: it may hold a password.
        let invalid = |reason: &str| InvalidUrlContext(format!("invalid base URI: {reason}"));
        let uri: Uri = base.parse().map_err(|_| invalid("not a URI"))?;
        let scheme = match uri.scheme_str() {
            Some("http") => "http",
            Some("https") => "https",
            _ => return Err(invalid("the scheme must be `http` or `https`")),
        };
        let authority = uri.authority().ok_or_else(|| invalid("missing host"))?;
        if authority.as_str().contains('@') {
            return Err(invalid("user info is not allowed"));
        }
        if authority.host().is_empty() {
            return Err(invalid("missing host"));
        }
        if !matches!(uri.path(), "" | "/") || uri.query().is_some() {
            return Err(invalid("a path or query is not allowed"));
        }
        let default_port = if scheme == "https" { 443 } else { 80 };
        let host = authority.host();
        // `Authority::port` reads an unparsable port as no port at all.
        let port_given = authority.as_str().len() > host.len();
        let base = match authority.port_u16() {
            None if port_given => return Err(invalid("the port must be a number up to 65535")),
            Some(port) if port != default_port => format!("{scheme}://{host}:{port}"),
            _ => format!("{scheme}://{host}"),
        };
        Ok(UrlContext { base })
    }

    /// The absolute URL of a path generated by [`path!`].
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }
}

#[doc(hidden)]
pub mod __private {
    use super::{RouteInfo, Segment, percent_encode};

    /// Builds the path of a route from one value per placeholder, in path
    /// order (`None` for an omitted placeholder with a default). Trailing
    /// placeholders whose value is their default are left out.
    pub fn generate_path(segments: &[Segment], values: &[Option<String>]) -> String {
        let mut placeholder = 0;
        let mut parts: Vec<(&Segment, Option<&str>)> = Vec::with_capacity(segments.len());
        for segment in segments {
            let value = match segment {
                Segment::Param { .. } => {
                    placeholder += 1;
                    values[placeholder - 1].as_deref()
                }
                Segment::Static(_) => None,
            };
            parts.push((segment, value));
        }
        while let Some((
            Segment::Param {
                default: Some(default),
                ..
            },
            value,
        )) = parts.last()
        {
            if value.is_some_and(|v| v != *default) {
                break;
            }
            parts.pop();
        }
        let parts: Vec<String> = parts
            .into_iter()
            .map(|(segment, value)| match (segment, value) {
                (Segment::Static(text), _) => (*text).to_string(),
                (Segment::Param { default, .. }, value) => {
                    let value = value
                        .or(*default)
                        .expect("required placeholders have a value");
                    // A segment of dots would be resolved away by clients:
                    // encoded like Symfony's UrlGenerator does.
                    match percent_encode(value).as_str() {
                        "." => "%2E".to_string(),
                        ".." => "%2E%2E".to_string(),
                        encoded => encoded.to_string(),
                    }
                }
            })
            .collect();
        format!("/{}", parts.join("/"))
    }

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

    /// Segments before the first placeholder with a default: the shortest
    /// path registered for the route.
    const fn required(segments: &[Segment]) -> usize {
        let mut i = 0;
        while i < segments.len() {
            if let Segment::Param {
                default: Some(_), ..
            } = segments[i]
            {
                return i;
            }
            i += 1;
        }
        i
    }

    /// Same structure (length, static text, placeholder positions) with a
    /// placeholder named differently somewhere: axum refuses to register both
    /// (`/p/{id}/edit` and `/p/{slug}/edit`), while `/p/{id}/edit` and
    /// `/p/{slug}/preview` are fine.
    const fn same_shape_other_names(a: &[Segment], b: &[Segment], len: usize) -> bool {
        let mut names_differ = false;
        let mut i = 0;
        while i < len {
            match (&a[i], &b[i]) {
                (Segment::Static(x), Segment::Static(y)) => {
                    if !same(x, y) {
                        return false;
                    }
                }
                (Segment::Param { name: x, .. }, Segment::Param { name: y, .. }) => {
                    if !same(x, y) {
                        names_differ = true;
                    }
                }
                _ => return false,
            }
            i += 1;
        }
        names_differ
    }

    /// Compares every path each route registers: the full one and each
    /// shorter one left when trailing defaults are omitted.
    const fn placeholder_names_clash(a: &[Segment], b: &[Segment]) -> bool {
        let mut len = required(a);
        while len <= a.len() {
            if len >= required(b) && len <= b.len() && same_shape_other_names(a, b, len) {
                return true;
            }
            len += 1;
        }
        false
    }

    pub const fn assert_unique_names(routes: &[&RouteInfo]) {
        let mut i = 0;
        while i < routes.len() {
            let mut j = i + 1;
            while j < routes.len() {
                if same(routes[i].name, routes[j].name) {
                    panic!("{}", routes[j].duplicate_error);
                }
                if placeholder_names_clash(routes[i].segments, routes[j].segments) {
                    panic!("{}", routes[j].placeholder_conflict_error);
                }
                j += 1;
            }
            i += 1;
        }
    }
}

/// The application's routes, in declaration order. Built by [`routes!`].
pub struct Routes<S = ()> {
    entries: Vec<(&'static RouteInfo, MethodRouter<S>)>,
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
        self.entries.push((info, on(filter, handler)));
        self
    }

    /// Declared routes, in declaration order.
    pub fn infos(&self) -> impl Iterator<Item = &'static RouteInfo> + '_ {
        self.entries.iter().map(|(info, _)| *info)
    }

    /// Renders the route table like `bin/console debug:router`.
    pub fn debug_router(&self) -> String {
        render_table(self.infos())
    }

    /// Gives the handlers their state and returns a plain axum router with
    /// one axum route per declared path (and per shorter path left when
    /// trailing defaults are omitted). Routes sharing a path are tried in
    /// declaration order; anything else is left to the application's router
    /// (its `.fallback()`, its other routes, its middleware).
    pub fn with_state(self, state: S) -> axum::Router {
        let mut groups: Vec<(String, Vec<Candidate>)> = Vec::new();
        for (info, method_router) in self.entries {
            let handler = method_router.with_state(state.clone());
            let requirements = Arc::new(Requirements::new(info));
            let optional = info
                .segments
                .iter()
                .rev()
                .take_while(|s| {
                    matches!(
                        s,
                        Segment::Param {
                            default: Some(_),
                            ..
                        }
                    )
                })
                .count();
            for missing in 0..=optional {
                let kept = &info.segments[..info.segments.len() - missing];
                let target = if missing == 0 {
                    Target::Direct(handler.clone())
                } else {
                    let tail = &info.segments[kept.len()..];
                    let values: Vec<String> = tail
                        .iter()
                        .map(|s| match s {
                            Segment::Param {
                                default: Some(d), ..
                            } => percent_encode(d),
                            _ => unreachable!("only trailing placeholders have defaults"),
                        })
                        .collect();
                    Target::WithDefaults {
                        tail: format!("/{}", values.join("/"))
                            .parse()
                            .expect("percent-encoded defaults"),
                        router: axum::Router::new()
                            .route_service(&axum_path(tail), RestoreUri(handler.clone())),
                    }
                };
                let candidate = Candidate {
                    info,
                    requirements: requirements.clone(),
                    target,
                };
                let pattern = axum_path(kept);
                match groups.iter_mut().find(|(p, _)| *p == pattern) {
                    Some((_, candidates)) => candidates.push(candidate),
                    None => groups.push((pattern, vec![candidate])),
                }
            }
        }
        groups
            .into_iter()
            .fold(axum::Router::new(), |router, (pattern, candidates)| {
                router.route_service(
                    &pattern,
                    Dispatcher {
                        candidates: Arc::new(candidates),
                    },
                )
            })
    }
}

impl Routes<()> {
    /// Returns a plain axum router for handlers without state.
    pub fn into_router(self) -> axum::Router {
        self.with_state(())
    }
}

/// The axum path for these segments: placeholders without requirement.
fn axum_path(segments: &[Segment]) -> String {
    let segments: Vec<String> = segments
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

/// Requirement of each placeholder of a route, anchored. `None` is Symfony's
/// default requirement, `[^/]+`.
struct Requirements(Vec<(&'static str, Option<Regex>)>);

impl Requirements {
    fn new(info: &RouteInfo) -> Self {
        Requirements(
            info.segments
                .iter()
                .filter_map(|segment| match segment {
                    Segment::Param {
                        name, requirement, ..
                    } => Some((
                        *name,
                        requirement.map(|req| {
                            Regex::new(&format!("^(?:{req})$")).expect("checked by #[route]")
                        }),
                    )),
                    Segment::Static(_) => None,
                })
                .collect(),
        )
    }

    /// Checks the values axum captured, decoded as the handler receives them.
    /// Captures from an enclosing `nest` path are not this route's.
    fn accept(&self, params: &RawPathParams) -> bool {
        params.iter().all(
            |(name, value)| match self.0.iter().find(|(n, _)| *n == name) {
                Some((_, Some(regex))) => regex.is_match(value),
                Some((_, None)) => !value.contains('/'),
                None => true,
            },
        )
    }
}

#[derive(Clone)]
enum Target {
    /// axum matched the declared path: call the handler as is.
    Direct(MethodRouter),
    /// axum matched the path without its trailing defaults: route the
    /// defaults alone (`/1` against `/{page}`) through an inner router, which
    /// appends their values to `Path` and their pattern to `MatchedPath`,
    /// then [`RestoreUri`] gives the handler the URI it was sent.
    WithDefaults { tail: Uri, router: axum::Router },
}

struct Candidate {
    info: &'static RouteInfo,
    requirements: Arc<Requirements>,
    target: Target,
}

impl Candidate {
    fn allows(&self, method: &Method) -> bool {
        self.info.methods.iter().any(|m| {
            *m == method.as_str() || (*method == Method::HEAD && *m == Method::GET.as_str())
        })
    }
}

/// Escapes every byte that is not allowed as is in a path segment.
fn percent_encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => (b as char).to_string(),
            b'-' | b'.' | b'_' | b'~' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' => {
                (b as char).to_string()
            }
            b'+' | b',' | b';' | b'=' | b':' | b'@' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The URI the dispatcher received, put back by [`RestoreUri`].
#[derive(Clone)]
struct DispatchedUri(Uri);

/// Calls the handler with the URI the dispatcher received.
#[derive(Clone)]
struct RestoreUri(MethodRouter);

impl tower::Service<Request> for RestoreUri {
    type Response = Response;
    type Error = Infallible;
    type Future = <MethodRouter as tower::Service<Request>>::Future;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, mut req: Request) -> Self::Future {
        if let Some(DispatchedUri(uri)) = req.extensions_mut().remove() {
            *req.uri_mut() = uri;
        }
        tower::Service::call(&mut self.0, req)
    }
}

/// Serves one axum path: picks the first route sharing it whose requirements
/// and methods accept the request, else answers 404 or 405 with `Allow`.
#[derive(Clone)]
struct Dispatcher {
    candidates: Arc<Vec<Candidate>>,
}

impl tower::Service<Request> for Dispatcher {
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request) -> Self::Future {
        let candidates = self.candidates.clone();
        Box::pin(async move {
            let (mut parts, body) = req.into_parts();
            // A capture that is not valid UTF-8 once decoded matches nothing.
            let params = RawPathParams::from_request_parts(&mut parts, &())
                .await
                .ok();
            let mut req = Request::from_parts(parts, body);
            let mut allowed: Vec<&'static str> = Vec::new();
            for candidate in candidates.iter() {
                if !params
                    .as_ref()
                    .is_some_and(|p| candidate.requirements.accept(p))
                {
                    continue;
                }
                if !candidate.allows(req.method()) {
                    // GET routes also serve HEAD, so `Allow` says so.
                    for method in candidate.info.methods {
                        let implied: &[&'static str] = if *method == "GET" {
                            &["GET", "HEAD"]
                        } else {
                            std::slice::from_ref(method)
                        };
                        for method in implied {
                            if !allowed.contains(method) {
                                allowed.push(method);
                            }
                        }
                    }
                    continue;
                }
                let matched = MatchedRoute::new(candidate.info, params.as_ref());
                // Symfony's RouterListener: one line per routed request.
                tracing::info!(
                    channel = "request",
                    route = matched.name(),
                    method = %req.method(),
                    request_uri = %req.uri(),
                    "Matched route \"{}\".",
                    matched.name()
                );
                if let Some(RouteRecorder(slot)) = req.extensions().get::<RouteRecorder>() {
                    let _ = slot.set(matched.clone());
                }
                req.extensions_mut().insert(matched.clone());
                let response = match &candidate.target {
                    Target::Direct(handler) => {
                        tower::Service::call(&mut handler.clone(), req).await
                    }
                    Target::WithDefaults { tail, router } => {
                        let dispatched = std::mem::replace(req.uri_mut(), tail.clone());
                        req.extensions_mut().insert(DispatchedUri(dispatched));
                        // A root route has `/` as outer pattern: drop it so the
                        // inner router does not produce `//{page}`.
                        if req
                            .extensions()
                            .get::<MatchedPath>()
                            .is_some_and(|m| m.as_str() == "/")
                        {
                            req.extensions_mut().remove::<MatchedPath>();
                        }
                        tower::Service::call(&mut router.clone(), req).await
                    }
                };
                return response.map(|mut response| {
                    response.extensions_mut().insert(matched);
                    response
                });
            }
            Ok(if allowed.is_empty() {
                StatusCode::NOT_FOUND.into_response()
            } else {
                let allow = HeaderValue::from_str(&allowed.join(", ")).expect("method names");
                (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, allow)]).into_response()
            })
        })
    }
}
