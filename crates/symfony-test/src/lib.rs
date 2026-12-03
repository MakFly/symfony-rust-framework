//! Test client and Symfony-style response assertions (US-10.1, DEV-SFR-57).
//!
//! Rust counterpart of Symfony's `WebTestCase`, `KernelBrowser` and the
//! `assertResponse*` assertions. [`Client`] drives an axum `Router` (or any
//! tower service) in memory with `ServiceExt::oneshot`: no socket, no server.
//!
//! Tests are written with the [`test`] attribute, exposed here as
//! `#[symfony_test::test]` until the `symfony` facade crate re-exports it as
//! `#[symfony::test]`. Each test calls the factory given as `app = ...` to
//! build its own application, so no state leaks between tests:
//!
//! ```ignore
//! use axum::http::Method;
//! use symfony_test::Client;
//!
//! fn app() -> axum::Router { /* build the application */ }
//!
//! #[symfony_test::test(app = app)]
//! async fn home_page_works(client: Client) {
//!     client.request(Method::GET, "/").await.assert_response_is_successful();
//! }
//! ```
//!
//! Not provided yet: `login_user(&user)`, which needs the security component
//! (US-5.x, milestone M3).

use std::convert::Infallible;
use std::fmt;

use axum::body::{Body, Bytes, HttpBody};
use axum::http::{
    HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, Uri, header,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tower::util::BoxCloneSyncService;
use tower::{Service, ServiceExt};

pub use symfony_test_macros::test;

/// Redirects followed in a row before the client gives up on a loop.
const MAX_REDIRECTS: usize = 20;

/// Body characters shown in failure messages and `Debug` output.
const BODY_PREVIEW: usize = 256;

/// In-memory HTTP client, the counterpart of Symfony's `KernelBrowser`.
///
/// Redirects are not followed unless [`Client::follow_redirects`] turns it on,
/// as in Symfony.
pub struct Client {
    service: BoxCloneSyncService<Request<Body>, Response<Body>, Infallible>,
    follow_redirects: bool,
}

impl Client {
    /// Wraps an axum `Router` or any cloneable tower service that never fails.
    pub fn new<S, B>(service: S) -> Self
    where
        S: Service<Request<Body>, Response = Response<B>, Error = Infallible>
            + Clone
            + Send
            + Sync
            + 'static,
        S::Future: Send + 'static,
        B: HttpBody<Data = Bytes> + Send + 'static,
        B::Error: Into<axum::BoxError>,
    {
        let service = service.map_response(|response: Response<B>| response.map(Body::new));
        Self {
            service: BoxCloneSyncService::new(service),
            follow_redirects: false,
        }
    }

    /// Follows `3xx` responses that carry a `Location` header when `true`.
    pub fn follow_redirects(&mut self, follow: bool) {
        self.follow_redirects = follow;
    }

    /// Sends a request with no body.
    pub async fn request(&self, method: Method, uri: &str) -> TestResponse {
        self.send(build(method, uri, HeaderMap::new(), Bytes::new()))
            .await
    }

    /// Sends `body` serialized as JSON, with JSON `Content-Type` and `Accept`
    /// headers (Symfony's `jsonRequest`).
    pub async fn json(&self, method: Method, uri: &str, body: &impl Serialize) -> TestResponse {
        let body = serde_json::to_vec(body).expect("the request body serializes to JSON");
        let json = HeaderValue::from_static("application/json");
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, json.clone());
        headers.insert(header::ACCEPT, json);
        self.send(build(method, uri, headers, Bytes::from(body)))
            .await
    }

    /// Sends a fully built request, for headers or bodies the helpers above
    /// do not cover. Panics when a body cannot be read; [`Client::try_send`]
    /// returns that error instead.
    pub async fn send(&self, request: Request<Body>) -> TestResponse {
        self.try_send(request)
            .await
            .unwrap_or_else(|error| panic!("{error}"))
    }

    /// Like [`Client::send`], but returns body read errors to the caller.
    pub async fn try_send(&self, request: Request<Body>) -> Result<TestResponse, ClientError> {
        if !self.follow_redirects {
            // Streamed as is: the handler may answer before the body ends.
            return TestResponse::read(self.call(request).await).await;
        }
        // Method, URI, version, headers and extensions travel as is; only the
        // body is buffered so a 307 or 308 can replay it.
        let (mut parts, body) = request.into_parts();
        let mut body = read(body).await.map_err(ClientError::RequestBody)?;
        let mut redirects = 0;
        loop {
            let request = Request::from_parts(parts.clone(), Body::from(body.clone()));
            let response = self.call(request).await;
            let next = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .filter(|_| response.status().is_redirection())
                .and_then(|location| resolve(&parts.uri, location));
            let Some(next) = next else {
                return TestResponse::read(response).await;
            };
            redirects += 1;
            assert!(
                redirects <= MAX_REDIRECTS,
                "The maximum number ({MAX_REDIRECTS}) of redirections was reached."
            );
            parts.uri = next;
            // 307 and 308 replay the request as is; the others become a GET
            // without body, like Symfony's browser.
            if !matches!(
                response.status(),
                StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT
            ) {
                parts.method = Method::GET;
                body = Bytes::new();
                parts.headers.remove(header::CONTENT_TYPE);
                parts.headers.remove(header::CONTENT_LENGTH);
            }
        }
    }

    async fn call(&self, request: Request<Body>) -> Response<Body> {
        match self.service.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        }
    }
}

fn build(method: Method, uri: &str, headers: HeaderMap, body: Bytes) -> Request<Body> {
    let mut request = Request::new(Body::from(body));
    *request.method_mut() = method;
    *request.uri_mut() = uri
        .parse()
        .unwrap_or_else(|error| panic!("invalid request URI {uri:?}: {error}"));
    *request.headers_mut() = headers;
    request
}

async fn read(body: Body) -> Result<Bytes, axum::Error> {
    axum::body::to_bytes(body, usize::MAX).await
}

/// A body the client could not read.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("the request body could not be read: {0}")]
    RequestBody(axum::Error),
    #[error("the response body could not be read: {0}")]
    ResponseBody(axum::Error),
}

/// Resolves a `Location` header against the URI that produced it, following
/// RFC 3986 section 5.2 (the fragment is dropped).
///
/// Returns `None` when the location names another host than the current one
/// (`localhost` when the request URI has no host): the client has no network,
/// so it stops there and hands back the redirect, and the request headers
/// (`Authorization`, `Cookie`) never leave for that host.
fn resolve(current: &Uri, location: &str) -> Option<Uri> {
    let location = location.split('#').next().unwrap_or_default();
    let absolute = match location.strip_prefix("//") {
        Some(_) => format!("{}:{location}", current.scheme_str().unwrap_or("http")),
        None => location.to_owned(),
    };
    if let Ok(target) = absolute.parse::<Uri>()
        && target.scheme().is_some()
    {
        let host = current
            .authority()
            .map_or("localhost", |authority| authority.as_str());
        if target.authority().map(|authority| authority.as_str()) != Some(host) {
            return None;
        }
        let path = target.path_and_query().map_or("/", |path| path.as_str());
        return Some(if current.authority().is_some() {
            target
        } else {
            path.parse().ok()?
        });
    }
    let (path, query) = match location.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (location, None),
    };
    let base = current.path();
    let (path, query) = if path.is_empty() {
        (base.to_owned(), query.or(current.query()))
    } else if path.starts_with('/') {
        (remove_dot_segments(path), query)
    } else {
        let directory = &base[..=base.rfind('/').unwrap_or(0)];
        (remove_dot_segments(&format!("{directory}{path}")), query)
    };
    let query = query.map(|query| format!("?{query}")).unwrap_or_default();
    let target = match (current.scheme_str(), current.authority()) {
        (Some(scheme), Some(authority)) => format!("{scheme}://{authority}{path}{query}"),
        _ => format!("{path}{query}"),
    };
    Some(
        target
            .parse()
            .unwrap_or_else(|error| panic!("invalid redirect location {location:?}: {error}")),
    )
}

/// RFC 3986 section 5.2.4 for an absolute path: drops `.` and `..` segments.
fn remove_dot_segments(path: &str) -> String {
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    let mut output: Vec<&str> = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        let last = index + 1 == segments.len();
        match *segment {
            "." => {}
            ".." => {
                output.pop();
            }
            segment => output.push(segment),
        }
        if last && matches!(*segment, "." | "..") {
            output.push("");
        }
    }
    format!("/{}", output.join("/"))
}

/// A response read into memory, with Symfony's `assertResponse*` assertions.
///
/// Assertions panic with a message naming what was expected and what came
/// back, and return `&Self` so they chain. Failure messages and `Debug` show
/// the status, the redacted headers and the first 256 characters
/// of the body only, so tokens do not end up in CI logs.
pub struct TestResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl TestResponse {
    async fn read(response: Response<Body>) -> Result<Self, ClientError> {
        let (parts, body) = response.into_parts();
        Ok(Self {
            status: parts.status,
            headers: parts.headers,
            body: read(body).await.map_err(ClientError::ResponseBody)?,
        })
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub fn body(&self) -> &Bytes {
        &self.body
    }

    /// The body as UTF-8 text (invalid bytes are replaced).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The body parsed as JSON.
    pub fn json<T: DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body).unwrap_or_else(|error| {
            panic!(
                "The response body is not valid JSON ({error}).\n{}",
                self.summary()
            )
        })
    }

    /// Symfony's `assertResponseIsSuccessful`: the status is `2xx`.
    pub fn assert_response_is_successful(&self) -> &Self {
        assert!(
            self.status.is_success(),
            "Failed asserting that the Response is successful.\n{}",
            self.summary()
        );
        self
    }

    /// Symfony's `assertResponseStatusCodeSame`.
    pub fn assert_response_status_code_same(&self, expected: u16) -> &Self {
        assert!(
            self.status.as_u16() == expected,
            "Failed asserting that the Response status code is {expected}.\n{}",
            self.summary()
        );
        self
    }

    /// Symfony's `assertResponseRedirects`: the status is one of Symfony's
    /// redirect codes (201, 301, 302, 303, 307, 308) and a `Location` header
    /// is present; when given, the location and the status code match. A
    /// `304 Not Modified` is not a redirect.
    pub fn assert_response_redirects(
        &self,
        expected_location: Option<&str>,
        expected_code: Option<u16>,
    ) -> &Self {
        assert!(
            matches!(self.status.as_u16(), 201 | 301 | 302 | 303 | 307 | 308)
                && self.headers.contains_key(header::LOCATION),
            "Failed asserting that the Response is redirected.\n{}",
            self.summary()
        );
        if let Some(expected) = expected_location {
            let location = self
                .headers
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok());
            assert!(
                location == Some(expected),
                "Failed asserting that the Response is redirected to \"{expected}\".\n{}",
                self.summary()
            );
        }
        if let Some(expected) = expected_code {
            self.assert_response_status_code_same(expected);
        }
        self
    }

    /// Asserts that the JSON body holds `expected` at `pointer`.
    ///
    /// `pointer` is a JSON Pointer (RFC 6901): `""` is the whole document,
    /// `/user/name` a field, `/items/0` an array element, `~1` escapes `/`
    /// and `~0` escapes `~`.
    pub fn assert_json_path(&self, pointer: &str, expected: impl Serialize) -> &Self {
        let expected = serde_json::to_value(expected).expect("the expected value serializes");
        let document: Value = self.json();
        let actual = document.pointer(pointer).unwrap_or_else(|| {
            panic!(
                "Failed asserting that the JSON path \"{pointer}\" exists.\n{}",
                self.summary()
            )
        });
        assert!(
            *actual == expected,
            "Failed asserting that the JSON path \"{pointer}\" is {expected}, got {actual}.\n{}",
            self.summary()
        );
        self
    }

    fn summary(&self) -> String {
        let location = self
            .headers
            .get(header::LOCATION)
            .map(|value| format!("Location: {}\n", redact(&header::LOCATION, value)))
            .unwrap_or_default();
        format!("HTTP {}\n{location}\n{}", self.status, self.body_preview())
    }

    fn body_preview(&self) -> String {
        let text = self.text();
        match text.char_indices().nth(BODY_PREVIEW) {
            Some((end, _)) => format!("{}... ({} bytes, truncated)", &text[..end], self.body.len()),
            None => text,
        }
    }
}

impl fmt::Debug for TestResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers: Vec<String> = self
            .headers
            .iter()
            .map(|(name, value)| format!("{name}: {}", redact(name, value)))
            .collect();
        formatter
            .debug_struct("TestResponse")
            .field("status", &self.status)
            .field("headers", &headers)
            .field("body", &self.body_preview())
            .finish()
    }
}

/// Hides credentials in a header value: `Authorization`, `Cookie` and
/// `Set-Cookie` entirely, the query and fragment of a `Location`.
fn redact(name: &HeaderName, value: &HeaderValue) -> String {
    let Ok(value) = value.to_str() else {
        return "[non-UTF-8]".to_owned();
    };
    if [header::AUTHORIZATION, header::COOKIE, header::SET_COOKIE].contains(name) {
        "[redacted]".to_owned()
    } else if *name == header::LOCATION
        && let Some(end) = value.find(['?', '#'])
    {
        format!("{}{}[redacted]", &value[..end], &value[end..=end])
    } else {
        value.to_owned()
    }
}

#[doc(hidden)]
pub mod __private {
    use std::future::Future;

    /// Runs one test body on its own single-threaded Tokio runtime.
    pub fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime starts")
            .block_on(future)
    }
}

#[cfg(test)]
mod tests {
    use super::{Uri, resolve};

    /// RFC 3986 section 5.4.1 examples, base `http://a/b/c/d;p?q`.
    #[test]
    fn resolve_follows_rfc_3986() {
        let base: Uri = "http://a/b/c/d;p?q".parse().unwrap();
        let cases = [
            ("g", "http://a/b/c/g"),
            ("./g", "http://a/b/c/g"),
            ("g/", "http://a/b/c/g/"),
            ("/g", "http://a/g"),
            ("?y", "http://a/b/c/d;p?y"),
            ("g?y", "http://a/b/c/g?y"),
            ("#s", "http://a/b/c/d;p?q"),
            ("g#s", "http://a/b/c/g"),
            ("", "http://a/b/c/d;p?q"),
            (".", "http://a/b/c/"),
            ("./", "http://a/b/c/"),
            ("..", "http://a/b/"),
            ("../g", "http://a/b/g"),
            ("../..", "http://a/"),
            ("../../g", "http://a/g"),
            ("../../../g", "http://a/g"),
            ("/./g", "http://a/g"),
            ("/../g", "http://a/g"),
            ("g/../h", "http://a/b/c/h"),
            ("http://a/x?y", "http://a/x?y"),
        ];
        for (location, expected) in cases {
            assert_eq!(
                resolve(&base, location).unwrap().to_string(),
                expected,
                "{location:?}"
            );
        }
        let base: Uri = "/catalogue/articles".parse().unwrap();
        assert_eq!(
            resolve(&base, "?page=2").unwrap(),
            "/catalogue/articles?page=2"
        );
        assert_eq!(resolve(&base, "http://localhost/x").unwrap(), "/x");
        assert_eq!(resolve(&base, "//other/x"), None);
        assert_eq!(resolve(&base, "https://idp.example/login"), None);
    }
}
