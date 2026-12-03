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
//! - [`ProblemLayer`]: the `ErrorListener` equivalent. It turns panics into
//!   500 problems and, when `debug` is on, adds the message and the error
//!   source chain to unhandled errors.
//! - [`empty_errors_as_problem`]: opt-in, renders axum's body-less 404 and
//!   405 responses as problems.

use std::any::{Any, type_name};
use std::collections::BTreeMap;
use std::error::Error as StdError;
use std::fmt;
use std::future::{Future, poll_fn};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{Body, HttpBody};
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Serialize, Serializer};
use tower::{Layer, Service};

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

    /// Client-facing explanation. It is always rendered, `debug` or not.
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let body = serde_json::to_vec(&self).expect("a problem always serializes to JSON");
        let mut response = (self.status, body).into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(PROBLEM_CONTENT_TYPE),
        );
        response
    }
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
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, String>,
    /// `urn:uuid:<constraint code>` when the constraint has a code.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub type_: Option<String>,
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

/// An error a handler does not handle. Any `std::error::Error` converts
/// into it with `?`. It renders as a 500 problem with no detail; under a
/// [`ProblemLayer`] in debug mode the problem also gets the message, the
/// error type as `class` and the source chain as `trace`.
pub struct Error {
    source: Box<dyn StdError + Send + Sync>,
    class: &'static str,
}

impl<E: StdError + Send + Sync + 'static> From<E> for Error {
    fn from(error: E) -> Self {
        Self {
            source: Box::new(error),
            class: type_name::<E>(),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Error")
            .field("class", &self.class)
            .field("source", &self.source)
            .finish()
    }
}

/// Debug details of an unhandled error, carried from [`Error`] to
/// [`ProblemLayer`] in the response extensions.
#[derive(Clone)]
struct Unhandled {
    detail: String,
    class: Option<&'static str>,
    trace: Vec<String>,
}

impl Unhandled {
    fn into_problem(self, debug: bool) -> Problem {
        let problem = Problem::new(StatusCode::INTERNAL_SERVER_ERROR);
        if !debug {
            return problem;
        }
        Problem {
            detail: Some(self.detail),
            class: self.class,
            trace: Some(self.trace),
            ..problem
        }
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        tracing::error!(class = self.class, error = %self.source, "unhandled error");
        let mut trace = Vec::new();
        let mut cause = self.source.source();
        while let Some(error) = cause {
            trace.push(error.to_string());
            cause = error.source();
        }
        let unhandled = Unhandled {
            detail: self.source.to_string(),
            class: Some(self.class),
            trace,
        };
        let mut response = Problem::new(StatusCode::INTERNAL_SERVER_ERROR).into_response();
        response.extensions_mut().insert(unhandled);
        response
    }
}

/// Tower layer that renders unhandled errors and panics as problems.
/// `debug` comes from the application's configuration (`dev` on, `prod` off).
#[derive(Debug, Clone, Copy)]
pub struct ProblemLayer {
    debug: bool,
}

impl ProblemLayer {
    pub fn new(debug: bool) -> Self {
        Self { debug }
    }
}

impl<S> Layer<S> for ProblemLayer {
    type Service = ProblemService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ProblemService {
            inner,
            debug: self.debug,
        }
    }
}

/// Service built by [`ProblemLayer`].
#[derive(Debug, Clone)]
pub struct ProblemService<S> {
    inner: S,
    debug: bool,
}

impl<S, B> Service<Request<B>> for ProblemService<S>
where
    S: Service<Request<B>, Response = Response>,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request<B>) -> Self::Future {
        let debug = self.debug;
        let future = match catch_unwind(AssertUnwindSafe(|| self.inner.call(request))) {
            Ok(future) => future,
            Err(payload) => return Box::pin(std::future::ready(Ok(panic_problem(payload, debug)))),
        };
        Box::pin(async move {
            let mut future = Box::pin(future);
            let outcome =
                poll_fn(
                    |cx| match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
                        Ok(Poll::Pending) => Poll::Pending,
                        Ok(Poll::Ready(result)) => Poll::Ready(Ok(result)),
                        Err(payload) => Poll::Ready(Err(payload)),
                    },
                )
                .await;
            match outcome {
                Ok(Ok(response)) => Ok(render_unhandled(response, debug)),
                Ok(Err(error)) => Err(error),
                Err(payload) => Ok(panic_problem(payload, debug)),
            }
        })
    }
}

fn render_unhandled(response: Response, debug: bool) -> Response {
    match (debug, response.extensions().get::<Unhandled>()) {
        (true, Some(unhandled)) => unhandled.clone().into_problem(true).into_response(),
        _ => response,
    }
}

fn panic_problem(payload: Box<dyn Any + Send>, debug: bool) -> Response {
    let detail = payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic with a non-string payload".to_owned());
    Unhandled {
        detail,
        class: None,
        trace: Vec::new(),
    }
    .into_problem(debug)
    .into_response()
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
    let (mut parts, _) = response.into_parts();
    let (problem_parts, body) = Problem::new(status).into_response().into_parts();
    parts.headers.extend(problem_parts.headers);
    Response::from_parts(parts, Body::new(body))
}
