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
//! With the `profiler` feature (DEV-SFR-81), [`Client::enable_profiler`]
//! profiles the next request, and [`Client::get_profile`] returns the last
//! response's profile, as Symfony's `enableProfiler()` and `getProfile()`.
//!
//! Not provided yet: `login_user(&user)`, which needs the security component
//! (US-5.x, milestone M3).

use std::convert::Infallible;
use std::fmt;

use axum::body::{Body, Bytes, HttpBody};
use axum::http::uri::Authority;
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
    #[cfg(feature = "profiler")]
    profiler: std::sync::Mutex<Profiling>,
}

/// The client's profiler state.
#[cfg(feature = "profiler")]
#[derive(Default)]
struct Profiling {
    /// Whether the next request asks to be profiled.
    enabled: bool,
    /// The last response's profile.
    last: Option<symfony_profiler::ProfileHandle>,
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
            #[cfg(feature = "profiler")]
            profiler: std::sync::Mutex::default(),
        }
    }

    /// Profiles the next request, even where the profiler does not collect
    /// by default (the `test` environment). Needs the profiler in the
    /// application: debug mode and the `profiler` feature.
    #[cfg(feature = "profiler")]
    pub fn enable_profiler(&self) {
        self.profiling().enabled = true;
    }

    /// The profile of the last response, once its request is over; `None`
    /// when that request was not profiled.
    #[cfg(feature = "profiler")]
    pub async fn get_profile(&self) -> Option<symfony_profiler::Profile> {
        let handle = self.profiling().last.clone()?;
        handle.profile().await
    }

    #[cfg(feature = "profiler")]
    fn profiling(&self) -> std::sync::MutexGuard<'_, Profiling> {
        self.profiler.lock().unwrap_or_else(|e| e.into_inner())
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
            let host = parts
                .headers
                .get(header::HOST)
                .and_then(|value| value.to_str().ok());
            let next = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .filter(|_| {
                    // Not 300, 304 or 305: those carry no redirect to follow.
                    matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308)
                })
                .and_then(|location| resolve(&parts.uri, host, location));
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
        #[cfg(feature = "profiler")]
        let mut request = request;
        #[cfg(feature = "profiler")]
        if std::mem::take(&mut self.profiling().enabled) {
            request
                .extensions_mut()
                .insert(symfony_profiler::EnableProfiler);
        }
        let response = match self.service.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        };
        #[cfg(feature = "profiler")]
        {
            self.profiling().last = response
                .extensions()
                .get::<symfony_profiler::ProfileHandle>()
                .cloned();
        }
        response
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
/// RFC 3986 section 5.2 (the fragment is dropped, dot segments are removed).
///
/// Returns `None`, so the client stops and hands back the redirect, when:
/// - the location names another host than the current one: the request URI's
///   host, else the `Host` header, else `localhost`. Hosts compare without
///   case, and ports compare after filling in each side's scheme default (80
///   or 443); a request URI without a scheme takes the location's. So
///   `http://app.test` and `http://app.test:80` agree, and both stop at
///   `https://app.test`. The client has no network, and the request headers
///   (`Authorization`, `Cookie`) never leave for another host.
/// - the location is not a valid URI reference.
fn resolve(current: &Uri, host_header: Option<&str>, location: &str) -> Option<Uri> {
    let location = location.split('#').next().unwrap_or_default();
    let absolute = match location.strip_prefix("//") {
        Some(_) => format!("{}:{location}", current.scheme_str().unwrap_or("http")),
        None => location.to_owned(),
    };
    let (prefix, path, query) = if let Ok(target) = absolute.parse::<Uri>()
        && let Some(scheme) = target.scheme_str()
    {
        let authority = target.authority()?;
        let host = current
            .authority()
            .map(Authority::as_str)
            .or(host_header)
            .unwrap_or("localhost");
        let current_scheme = current.scheme_str().unwrap_or(scheme);
        if origin(&host.parse().ok()?, current_scheme) != origin(authority, scheme) {
            return None;
        }
        let prefix = match current.authority() {
            Some(_) => format!("{scheme}://{authority}"),
            None => String::new(),
        };
        let path = remove_dot_segments(target.path());
        (prefix, path, target.query().map(str::to_owned))
    } else {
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
        let prefix = match (current.scheme_str(), current.authority()) {
            (Some(scheme), Some(authority)) => format!("{scheme}://{authority}"),
            _ => String::new(),
        };
        (prefix, path, query.map(str::to_owned))
    };
    let query = query.map(|query| format!("?{query}")).unwrap_or_default();
    format!("{prefix}{path}{query}").parse().ok()
}

/// Lowercase host and port, the port defaulting to the scheme's.
fn origin(authority: &Authority, scheme: &str) -> (String, Option<u16>) {
    let default = match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    };
    let port = authority.port_u16().or(default);
    (authority.host().to_ascii_lowercase(), port)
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
/// the status, the redacted headers and the first 256 characters of the body
/// only, with the values of sensitive JSON keys (see `SENSITIVE_KEYS`) hidden,
/// so tokens do not end up in CI logs.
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
        let text = match serde_json::from_slice::<Value>(&self.body) {
            Ok(mut document) => {
                redact_json(&mut document);
                document.to_string()
            }
            Err(_) => self.text(),
        };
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

/// JSON keys whose values are hidden in failure messages and `Debug`, matched
/// as substrings of the key lowercased with `-` read as `_` (`access_token`,
/// `X-Api-Key`...).
const SENSITIVE_KEYS: [&str; 8] = [
    "token",
    "password",
    "secret",
    "authorization",
    "cookie",
    "api_key",
    "apikey",
    "credential",
];

/// Replaces the value of every sensitive key, at any depth, with
/// `"[redacted]"`.
fn redact_json(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                let key = key.to_ascii_lowercase().replace('-', "_");
                if SENSITIVE_KEYS
                    .iter()
                    .any(|sensitive| key.contains(sensitive))
                {
                    *value = Value::String("[redacted]".to_owned());
                } else {
                    redact_json(value);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_json),
        _ => {}
    }
}

/// Hides credentials in a header value: values marked sensitive and
/// `Authorization`, `Cookie` and `Set-Cookie` entirely, the query and fragment
/// of a `Location`.
fn redact(name: &HeaderName, value: &HeaderValue) -> String {
    if value.is_sensitive()
        || [header::AUTHORIZATION, header::COOKIE, header::SET_COOKIE].contains(name)
    {
        return "[redacted]".to_owned();
    }
    let Ok(value) = value.to_str() else {
        return "[non-UTF-8]".to_owned();
    };
    if *name == header::LOCATION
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
                resolve(&base, None, location).unwrap().to_string(),
                expected,
                "{location:?}"
            );
        }
        let base: Uri = "/catalogue/articles".parse().unwrap();
        assert_eq!(
            resolve(&base, None, "?page=2").unwrap(),
            "/catalogue/articles?page=2"
        );
        assert_eq!(resolve(&base, None, "http://localhost/x").unwrap(), "/x");
        assert_eq!(resolve(&base, None, "//other/x"), None);
        assert_eq!(resolve(&base, None, "https://idp.example/login"), None);
    }

    #[test]
    fn resolve_compares_hosts_without_case_and_with_default_ports() {
        let base: Uri = "https://app.test/start".parse().unwrap();
        for location in ["https://APP.TEST/new", "https://app.test:443/new"] {
            assert!(resolve(&base, None, location).is_some(), "{location}");
        }
        assert_eq!(resolve(&base, None, "https://app.test:8443/new"), None);
        let base: Uri = "/start".parse().unwrap();
        assert_eq!(
            resolve(&base, Some("app.test:8080"), "http://app.test/new"),
            None
        );
    }

    #[test]
    fn resolve_removes_dot_segments_from_absolute_locations() {
        let base: Uri = "/start".parse().unwrap();
        assert_eq!(
            resolve(&base, None, "http://localhost/archive/../new").unwrap(),
            "/new"
        );
        let base: Uri = "http://a/start".parse().unwrap();
        assert_eq!(
            resolve(&base, None, "http://a/b/./c/../d?q").unwrap(),
            "http://a/b/d?q"
        );
    }

    #[test]
    fn resolve_gives_one_answer_for_equivalent_request_uris() {
        for base in ["http://app.test/start", "http://app.test:80/start"] {
            let base: Uri = base.parse().unwrap();
            assert!(
                resolve(&base, None, "http://app.test/new").is_some(),
                "{base}"
            );
            assert_eq!(resolve(&base, None, "https://app.test/new"), None, "{base}");
        }
    }

    #[test]
    fn json_keys_with_dashes_are_redacted() {
        let mut document = serde_json::json!({ "X-Api-Key": "SECRET", "user": "ada" });
        super::redact_json(&mut document);
        assert_eq!(
            document,
            serde_json::json!({ "X-Api-Key": "[redacted]", "user": "ada" })
        );
    }
}
