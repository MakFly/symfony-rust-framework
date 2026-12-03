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

use axum::body::{Body, Bytes, HttpBody};
use axum::http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, Uri, header};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tower::util::BoxCloneSyncService;
use tower::{Service, ServiceExt};

pub use symfony_test_macros::test;

/// Redirects followed in a row before the client gives up on a loop.
const MAX_REDIRECTS: usize = 20;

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
    /// do not cover.
    pub async fn send(&self, request: Request<Body>) -> TestResponse {
        let (parts, body) = request.into_parts();
        let mut body = read(body).await;
        let mut method = parts.method;
        let mut uri = parts.uri;
        let mut headers = parts.headers;
        let mut redirects = 0;
        loop {
            let mut request = Request::new(Body::from(body.clone()));
            *request.method_mut() = method.clone();
            *request.uri_mut() = uri.clone();
            *request.headers_mut() = headers.clone();
            let response = self.call(request).await;
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok());
            let (true, true, Some(location)) = (
                self.follow_redirects,
                response.status().is_redirection(),
                location,
            ) else {
                return TestResponse::read(response).await;
            };
            redirects += 1;
            assert!(
                redirects <= MAX_REDIRECTS,
                "The maximum number ({MAX_REDIRECTS}) of redirections was reached."
            );
            uri = resolve(&uri, location);
            // 307 and 308 replay the request as is; the others become a GET
            // without body, like Symfony's browser.
            if !matches!(
                response.status(),
                StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT
            ) {
                method = Method::GET;
                body = Bytes::new();
                headers.remove(header::CONTENT_TYPE);
                headers.remove(header::CONTENT_LENGTH);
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

async fn read(body: Body) -> Bytes {
    axum::body::to_bytes(body, usize::MAX)
        .await
        .expect("the body can be read")
}

/// Resolves a `Location` header against the URI that produced it. An absolute
/// URL keeps only its path and query, since the client has no network.
fn resolve(current: &Uri, location: &str) -> Uri {
    let target = if location.starts_with('/') {
        location.to_owned()
    } else if let Some(path) = location
        .parse::<Uri>()
        .ok()
        .filter(|uri| uri.scheme().is_some())
        .and_then(|uri| uri.path_and_query().cloned())
    {
        path.to_string()
    } else {
        let base = current.path();
        let directory = &base[..=base.rfind('/').unwrap_or(0)];
        format!("{directory}{location}")
    };
    target
        .parse()
        .unwrap_or_else(|error| panic!("invalid redirect location {location:?}: {error}"))
}

/// A response read into memory, with Symfony's `assertResponse*` assertions.
///
/// Assertions panic with a message naming what was expected and what came
/// back, and return `&Self` so they chain.
#[derive(Debug)]
pub struct TestResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl TestResponse {
    async fn read(response: Response<Body>) -> Self {
        let (parts, body) = response.into_parts();
        Self {
            status: parts.status,
            headers: parts.headers,
            body: read(body).await,
        }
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

    /// Symfony's `assertResponseRedirects`: the status is `3xx`, and, when
    /// given, the `Location` header and the status code match.
    pub fn assert_response_redirects(
        &self,
        expected_location: Option<&str>,
        expected_code: Option<u16>,
    ) -> &Self {
        assert!(
            self.status.is_redirection(),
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
            .and_then(|value| value.to_str().ok())
            .map(|location| format!("Location: {location}\n"))
            .unwrap_or_default();
        format!("HTTP {}\n{location}\n{}", self.status, self.text())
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
