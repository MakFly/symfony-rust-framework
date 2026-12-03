//! The page of a route that does not exist: HTML for a browser, a
//! problem for any other client.

use axum::body::{Body, HttpBody};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;

use crate::{Problem, with_problem_body};

/// The framework's 404 page, `{path}` and `{details}` filled in.
const DEFAULT_PAGE: &str = include_str!("not_found.html");

/// Renders the body-less 404 of an unmatched route (Symfony's
/// `NotFoundHttpException` page, `error404.html.twig`): an HTML page when
/// the client accepts `text/html`, else a `404` problem.
#[derive(Debug, Clone, Default)]
pub struct NotFoundPage {
    debug: bool,
    /// The application's own page, sent as it is.
    custom: Option<String>,
}

impl NotFoundPage {
    /// With `debug` on, the default page also shows the request and a link
    /// to its profile.
    pub fn new(debug: bool) -> Self {
        Self {
            debug,
            custom: None,
        }
    }

    /// Sends `html` instead of the framework's page, as Symfony's
    /// `templates/bundles/TwigBundle/Exception/error404.html.twig`.
    pub fn with_custom(mut self, html: String) -> Self {
        self.custom = Some(html);
        self
    }

    /// `response` unchanged unless it is a 404 without body or
    /// `Content-Type`; `request` is what the client sent.
    pub fn respond(
        &self,
        method: &Method,
        path: &str,
        request: &HeaderMap,
        response: Response,
    ) -> Response {
        let is_bare_404 = response.status() == StatusCode::NOT_FOUND
            && !response.headers().contains_key(header::CONTENT_TYPE)
            && response.body().size_hint().exact() == Some(0);
        if !is_bare_404 {
            return response;
        }
        // Symfony's RouterListener throws NotFoundHttpException, logged as
        // an error on the request channel.
        tracing::error!(
            channel = "request",
            "No route found for \"{method} {path}\""
        );
        if !accepts_html(request) {
            return with_problem_body(response, &Problem::new(StatusCode::NOT_FOUND));
        }
        let profile = response
            .headers()
            .get("x-debug-token")
            .and_then(|token| token.to_str().ok())
            .map(str::to_owned);
        let html = match &self.custom {
            Some(custom) => custom.clone(),
            None => self.render(method, path, profile.as_deref()),
        };
        let (mut parts, _) = response.into_parts();
        parts.headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=UTF-8"),
        );
        parts.headers.remove(header::CONTENT_LENGTH);
        Response::from_parts(parts, Body::from(html))
    }

    /// The framework's page for `path`; in debug mode with the method and
    /// a link to profile `token`.
    pub fn render(&self, method: &Method, path: &str, token: Option<&str>) -> String {
        let details = if self.debug {
            let profile = token.map_or_else(String::new, |token| {
                format!(
                    "\n        <a href=\"/_profiler/{}\">Open the profile of this request</a>",
                    escape(token)
                )
            });
            format!(
                "\n    <section class=\"details\" aria-label=\"Debug details\">\n        <dl>\n            <dt>Request</dt>\n            <dd>{} {}</dd>\n            <dt>Route</dt>\n            <dd>No route matches this method and path</dd>\n        </dl>{profile}\n    </section>",
                escape(method.as_str()),
                escape(path)
            )
        } else {
            String::new()
        };
        DEFAULT_PAGE
            .replace("{path}", &escape(path))
            .replace("{details}", &details)
    }
}

/// Whether the client lists `text/html` (a browser) with a non-zero weight.
fn accepts_html(request: &HeaderMap) -> bool {
    request
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|item| {
            let mut parts = item.split(';').map(str::trim);
            let media = parts.next().unwrap_or_default();
            let refused = parts.any(|param| {
                param
                    .strip_prefix("q=")
                    .and_then(|q| q.parse::<f32>().ok())
                    .is_some_and(|q| q == 0.0)
            });
            (media.eq_ignore_ascii_case("text/html")
                || media.eq_ignore_ascii_case("application/xhtml+xml"))
                && !refused
        })
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}
