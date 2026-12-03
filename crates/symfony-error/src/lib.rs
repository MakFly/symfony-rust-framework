//! RFC 9457 problem+json errors and the validation violations format (US-2.5, DEV-SFR-10).
//!
//! The JSON shape follows Symfony's `ProblemNormalizer` and
//! `ConstraintViolationListNormalizer`, field names included:
//!
//! - [`Problem`]: `type`, `title`, `status`, optional `detail`, and in debug
//!   mode `class` and `trace`. Rendered with `Content-Type:
//!   application/problem+json`.
//! - [`Problem::validation`]: the 422 body with its `violations` list
//!   (`propertyPath`, `title`, `template`, `parameters`, `type`). US-4.1
//!   reuses it for `#[MapRequestPayload]`.
//! - [`Error`]: what a handler returns with `?` for an error it does not
//!   handle. It renders as a 500 problem that never leaks the message.
//! - [`ProblemLayer`]: the `ErrorListener` equivalent. It turns panics and
//!   tower errors into 500 problems and, when `debug` is on, renders the
//!   full 500 problem: its `detail` and, for unhandled errors and panics,
//!   `class` and `trace`. A 500 built by the handler keeps the fields it
//!   set.
//!
//! Rules for what leaves the process:
//!
//! - A 500 response body is `type`, `title` and `status` only unless
//!   `debug` is on, even when the handler set a `detail`.
//! - Production logs carry the error class, the panic location and a
//!   correlation id (`error.id`), never the error or panic message. With
//!   `debug` on, a second log line carries the message under the same id.
//! - The first [`ProblemLayer::new`] installs a process-wide panic hook that
//!   wraps the previous one. A panic raised while a [`ProblemService`] polls
//!   its inner service skips the previous hook (so nothing reaches stderr):
//!   the hook logs `error.id` and `panic.location` instead, whether the
//!   panic is then caught by the layer or by the handler itself, and records
//!   both for the problem. Other panics, and every panic when built with
//!   `panic = "abort"`, go to the previous hook unchanged. An application
//!   that replaces the hook later loses this: panic messages reach stderr
//!   again and dev problems have no location. Create the first layer before
//!   spawning threads: std has no stable way to swap the hook atomically, so
//!   a panic on another thread during the swap gets the default hook.
//! - The `{{ value }}` violation parameter (the rejected input) is never
//!   serialized.
//! - [`Problem::unhandled`]: the full 500 problem a [`ProblemLayer`]
//!   rendered in debug mode, read from the response's extensions (what the
//!   profiler's exception collector shows; [`Problem::is_panic`] tells a
//!   caught panic from a returned problem). It is `None` on every response
//!   rendered outside debug mode, so `detail`, `class` and `trace` never
//!   become reachable from a production response.
//! - [`empty_errors_as_problem`]: opt-in, renders axum's body-less 404 and
//!   405 responses as problems.
//! - [`NotFoundPage`]: the 404 of an unmatched route, an HTML page for a
//!   browser (`Accept: text/html`) and a problem for any other client. In
//!   debug mode the page shows the request and links to its profile; it
//!   never shows the query string.

mod not_found;

pub use not_found::NotFoundPage;

use std::any::{Any, type_name};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt;
use std::future::{Future, poll_fn};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::Once;
use std::task::{Context, Poll, ready};

use axum::body::{Body, HttpBody};
use axum::http::{Extensions, HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Serialize, Serializer};
use tower::{BoxError, Layer, Service};
use uuid::Uuid;

/// Media type of every problem response.
pub const PROBLEM_CONTENT_TYPE: &str = "application/problem+json";
/// Symfony's default problem `type`.
pub const DEFAULT_TYPE: &str = "https://tools.ietf.org/html/rfc2616#section-10";
/// Symfony's default problem `title`.
pub const DEFAULT_TITLE: &str = "An error occurred";
/// `type` of a validation failure.
pub const VALIDATION_TYPE: &str = "https://symfony.com/errors/validation";
/// `title` of a validation failure.
pub const VALIDATION_TITLE: &str = "Validation Failed";
/// Violation parameter holding the rejected input, never serialized.
pub const VALUE_PARAMETER: &str = "{{ value }}";

/// Body sent if a problem fails to serialize: the production 500.
const FALLBACK_BODY: &str = r#"{"type":"https://tools.ietf.org/html/rfc2616#section-10","title":"An error occurred","status":500}"#;

/// An RFC 9457 problem details object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    #[serde(rename = "type")]
    type_: String,
    title: String,
    #[serde(serialize_with = "serialize_status")]
    status: StatusCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    class: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    violations: Option<Vec<Violation>>,
    /// Set where [`ProblemLayer`] catches a panic; never serialized.
    #[serde(skip)]
    panic: bool,
}

fn serialize_status<S: Serializer>(status: &StatusCode, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_u16(status.as_u16())
}

impl Problem {
    /// A problem with Symfony's default `type` and `title`, and no `detail`.
    pub fn new(status: StatusCode) -> Self {
        Self {
            type_: DEFAULT_TYPE.to_owned(),
            title: DEFAULT_TITLE.to_owned(),
            status,
            detail: None,
            class: None,
            trace: None,
            violations: None,
            panic: false,
        }
    }

    /// The 422 problem of a failed validation. `detail` lists one
    /// `propertyPath: title` line per violation, as Symfony does.
    pub fn validation(violations: Vec<Violation>) -> Self {
        let detail = violations
            .iter()
            .map(|violation| {
                if violation.property_path.is_empty() {
                    violation.title.clone()
                } else {
                    format!("{}: {}", violation.property_path, violation.title)
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        Self {
            type_: VALIDATION_TYPE.to_owned(),
            title: VALIDATION_TITLE.to_owned(),
            detail: Some(detail),
            violations: Some(violations),
            ..Self::new(StatusCode::UNPROCESSABLE_ENTITY)
        }
    }

    pub fn with_type(mut self, type_: impl Into<String>) -> Self {
        self.type_ = type_.into();
        self
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Client-facing explanation. On a 500 it is rendered only when
    /// [`ProblemLayer`] runs with `debug` on.
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn type_(&self) -> &str {
        &self.type_
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }

    /// The error's Rust type, for an unhandled error.
    pub fn class(&self) -> Option<&'static str> {
        self.class
    }

    /// The messages of the error's sources, or a panic's location.
    pub fn trace(&self) -> Option<&[String]> {
        self.trace.as_deref()
    }

    /// Whether [`ProblemLayer`] built it for a panic it caught.
    pub fn is_panic(&self) -> bool {
        self.panic
    }

    /// The full 500 problem of an unhandled error or a panic, as a
    /// [`ProblemLayer`] in debug mode rendered it into the response whose
    /// `extensions` these are. `None` for any other response, and for every
    /// response rendered outside debug mode.
    pub fn unhandled(extensions: &Extensions) -> Option<&Problem> {
        extensions
            .get::<RenderedProblem>()
            .map(|RenderedProblem(problem)| problem)
    }
}

/// The problem [`ProblemLayer`] rendered in debug mode, read by
/// [`Problem::unhandled`]. Only `finish` inserts it, with `debug` on.
#[derive(Clone)]
struct RenderedProblem(Problem);

impl Problem {
    /// Renders this problem as is, `detail` and debug fields included.
    fn render(&self) -> Response {
        let (status, body) = match serde_json::to_vec(self) {
            Ok(body) => (self.status, Body::from(body)),
            Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Body::from(FALLBACK_BODY)),
        };
        let mut response = (status, body).into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(PROBLEM_CONTENT_TYPE),
        );
        response
    }

    /// A 500 renders `type`, `title` and `status` only; the full problem
    /// waits in the extensions for [`ProblemLayer`] in debug mode.
    fn into_response_with_id(self, id: Option<Uuid>) -> Response {
        if self.status != StatusCode::INTERNAL_SERVER_ERROR {
            return self.render();
        }
        let public = Problem {
            type_: self.type_.clone(),
            title: self.title.clone(),
            ..Self::new(StatusCode::INTERNAL_SERVER_ERROR)
        };
        let mut response = public.render();
        response
            .extensions_mut()
            .insert(DebugProblem { problem: self, id });
        response
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        self.into_response_with_id(None)
    }
}

/// The full 500 problem and its correlation id, kept in the response
/// extensions until [`ProblemLayer`] decides whether to render it.
#[derive(Clone)]
struct DebugProblem {
    problem: Problem,
    id: Option<Uuid>,
}

/// One entry of a validation problem's `violations` list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Violation {
    pub property_path: String,
    /// The translated message.
    pub title: String,
    /// The message before parameter substitution.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// Serialized without [`VALUE_PARAMETER`].
    #[serde(
        serialize_with = "serialize_parameters",
        skip_serializing_if = "has_no_public_parameter"
    )]
    pub parameters: BTreeMap<String, String>,
    /// `urn:uuid:<constraint code>` when the constraint has a code.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub type_: Option<String>,
}

fn public_parameters(
    parameters: &BTreeMap<String, String>,
) -> impl Iterator<Item = (&String, &String)> {
    parameters
        .iter()
        .filter(|(name, _)| name.as_str() != VALUE_PARAMETER)
}

fn serialize_parameters<S: Serializer>(
    parameters: &BTreeMap<String, String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_map(public_parameters(parameters))
}

fn has_no_public_parameter(parameters: &BTreeMap<String, String>) -> bool {
    public_parameters(parameters).next().is_none()
}

impl Violation {
    pub fn new(property_path: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            property_path: property_path.into(),
            title: title.into(),
            template: None,
            parameters: BTreeMap::new(),
            type_: None,
        }
    }
}

/// An error a handler does not handle. Any `std::error::Error`, and
/// `tower::BoxError`, converts into it with `?`. It renders as a 500 problem
/// with no detail; under a [`ProblemLayer`] in debug mode the problem also
/// gets the message, the error type as `class` and the source chain as
/// `trace`. Its `Debug` output shows the class only.
pub struct Error {
    source: BoxError,
    class: &'static str,
}

impl<E: Into<BoxError>> From<E> for Error {
    fn from(error: E) -> Self {
        Self {
            source: error.into(),
            class: type_name::<E>(),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Error")
            .field("class", &self.class)
            .finish_non_exhaustive()
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        self.render()
    }
}

impl Error {
    fn render(&self) -> Response {
        let id = Uuid::new_v4();
        tracing::error!(error.id = %id, error.class = self.class, "unhandled error");
        let mut trace = Vec::new();
        let mut cause = self.source.source();
        while let Some(error) = cause {
            trace.push(error.to_string());
            cause = error.source();
        }
        Problem {
            detail: Some(self.source.to_string()),
            class: Some(self.class),
            trace: Some(trace),
            ..Problem::new(StatusCode::INTERNAL_SERVER_ERROR)
        }
        .into_response_with_id(Some(id))
    }
}

/// Tower layer that renders unhandled errors, tower errors and panics as
/// problems. `debug` comes from the application's configuration (`dev` on,
/// `prod` off).
#[derive(Debug, Clone, Copy)]
pub struct ProblemLayer {
    debug: bool,
}

impl ProblemLayer {
    pub fn new(debug: bool) -> Self {
        install_panic_hook();
        Self { debug }
    }
}

impl<S> Layer<S> for ProblemLayer {
    type Service = ProblemService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ProblemService {
            inner,
            debug: self.debug,
            ready_error: None,
        }
    }
}

/// Service built by [`ProblemLayer`]. It never fails: a `poll_ready` or
/// `call` error of the inner service becomes a 500 problem response. A
/// `poll_ready` error is terminal: every later request gets a 500 and the
/// inner service is never polled or called again.
#[derive(Debug)]
pub struct ProblemService<S> {
    inner: S,
    debug: bool,
    ready_error: Option<Error>,
}

impl<S: Clone> Clone for ProblemService<S> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            debug: self.debug,
            ready_error: None,
        }
    }
}

impl<S, B> Service<Request<B>> for ProblemService<S>
where
    S: Service<Request<B>, Response = Response>,
    S::Future: Send + 'static,
    S::Error: Into<BoxError>,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        if self.ready_error.is_none()
            && let Err(error) = ready!(self.inner.poll_ready(cx))
        {
            self.ready_error = Some(Error::from(error));
        }
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request<B>) -> Self::Future {
        let debug = self.debug;
        if let Some(error) = &self.ready_error {
            return Box::pin(std::future::ready(Ok(finish(error.render(), debug))));
        }
        let future = match catch_panic(|| self.inner.call(request)) {
            Ok(future) => future,
            Err(panic) => return Box::pin(std::future::ready(Ok(panic.into_response(debug)))),
        };
        Box::pin(async move {
            let mut future = Box::pin(future);
            let outcome = poll_fn(|cx| match catch_panic(|| future.as_mut().poll(cx)) {
                Ok(Poll::Pending) => Poll::Pending,
                Ok(Poll::Ready(result)) => Poll::Ready(Ok(result)),
                Err(panic) => Poll::Ready(Err(panic)),
            })
            .await;
            let response = match outcome {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => Error::from(error).into_response(),
                Err(panic) => return Ok(panic.into_response(debug)),
            };
            Ok(finish(response, debug))
        })
    }
}

/// In debug mode, swaps the public 500 body for the full problem, keeping
/// the response's status (an inner middleware may have changed it), headers
/// and extensions.
fn finish(response: Response, debug: bool) -> Response {
    if !debug {
        return response;
    }
    let Some(DebugProblem { mut problem, id }) =
        response.extensions().get::<DebugProblem>().cloned()
    else {
        return response;
    };
    problem.status = response.status();
    if let (Some(id), Some(detail)) = (id, &problem.detail) {
        tracing::error!(error.id = %id, error.detail = %detail, "unhandled error detail");
    }
    let mut response = with_problem_body(response, &problem);
    response.extensions_mut().insert(RenderedProblem(problem));
    response
}

/// Replaces the body with the problem's JSON, keeping status, headers and
/// extensions, and drops the old body's `Content-Length` and
/// `Content-Encoding`.
fn with_problem_body(response: Response, problem: &Problem) -> Response {
    let (mut parts, _) = response.into_parts();
    let body = problem.render().into_body();
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.remove(header::CONTENT_ENCODING);
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(PROBLEM_CONTENT_TYPE),
    );
    Response::from_parts(parts, body)
}

static PANIC_HOOK: Once = Once::new();

thread_local! {
    /// True while a [`ProblemService`] runs inner code on this thread.
    static CAPTURING: Cell<bool> = const { Cell::new(false) };
    /// Correlation id and location of the last panic captured on this thread.
    static CAPTURED_PANIC: Cell<Option<(Uuid, Option<String>)>> = const { Cell::new(None) };
}

fn install_panic_hook() {
    PANIC_HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if CAPTURING.get() && cfg!(panic = "unwind") {
                let id = Uuid::new_v4();
                let location = info.location().map(ToString::to_string);
                let logged = location.as_deref().unwrap_or("unknown");
                tracing::error!(error.id = %id, panic.location = logged, "panic");
                CAPTURED_PANIC.set(Some((id, location)));
            } else {
                previous(info);
            }
        }));
    });
}

/// A panic caught by [`ProblemService`]. The hook runs on the panicking
/// thread before unwinding, and `catch_unwind` returns on that same thread,
/// so the thread-local id and location belong to this panic. Both are
/// missing when the application replaced the hook.
struct Panic {
    payload: Box<dyn Any + Send>,
    captured: Option<(Uuid, Option<String>)>,
}

fn catch_panic<R>(f: impl FnOnce() -> R) -> Result<R, Panic> {
    let was_capturing = CAPTURING.replace(true);
    CAPTURED_PANIC.set(None);
    let result = catch_unwind(AssertUnwindSafe(f));
    CAPTURING.set(was_capturing);
    result.map_err(|payload| Panic {
        payload,
        captured: CAPTURED_PANIC.take(),
    })
}

impl Panic {
    fn into_response(self, debug: bool) -> Response {
        let (id, location) = self.captured.unwrap_or_else(|| (Uuid::new_v4(), None));
        let detail = self
            .payload
            .downcast_ref::<&str>()
            .map(|message| (*message).to_owned())
            .or_else(|| self.payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic with a non-string payload".to_owned());
        let problem = Problem {
            detail: Some(detail),
            trace: Some(location.into_iter().collect()),
            panic: true,
            ..Problem::new(StatusCode::INTERNAL_SERVER_ERROR)
        };
        finish(problem.into_response_with_id(Some(id)), debug)
    }
}

/// Opt-in response mapper: an error response with an empty body and no
/// `Content-Type` (axum's unmatched-route 404, its 405 with `Allow`) becomes
/// a problem with the same status and headers. Use it with
/// `axum::middleware::map_response(empty_errors_as_problem)`.
pub async fn empty_errors_as_problem(response: Response) -> Response {
    let status = response.status();
    let is_empty_error = (status.is_client_error() || status.is_server_error())
        && !response.headers().contains_key(header::CONTENT_TYPE)
        && response.body().size_hint().exact() == Some(0);
    if !is_empty_error {
        return response;
    }
    with_problem_body(response, &Problem::new(status))
}
