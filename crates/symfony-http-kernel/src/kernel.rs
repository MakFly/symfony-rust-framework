use std::convert::Infallible;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{
    CONTENT_DISPOSITION, CONTENT_ENCODING, CONTENT_LANGUAGE, CONTENT_LENGTH, CONTENT_LOCATION,
    CONTENT_RANGE, CONTENT_TYPE, ETAG, LAST_MODIFIED, TRANSFER_ENCODING,
};
use axum::http::{HeaderValue, StatusCode, request};
use axum::response::{IntoResponse, Response};
use symfony_stopwatch::{Stopwatch, StopwatchScope};
use tower::{Layer, Service};

use crate::terminate::{TerminateOnDrop, Termination, Terminations};
use crate::{
    EventDispatcher, IntoKernelError, KernelController, KernelError, KernelException,
    KernelRequest, KernelResponse, KernelTerminate,
};

/// Wraps a controller service and dispatches the kernel events around each
/// request. Controller errors (the service's error, or a [`KernelError`]
/// returned by an axum handler) go to `KernelException`; without a listener
/// that sets a response, the client gets a plain 500.
///
/// The kernel is always ready: the controller's readiness is awaited after
/// `KernelRequest`, so a listener can answer while the controller is busy,
/// and a readiness error reaches `KernelException`. Put load shedding or
/// concurrency limits inside the kernel, around the controller.
///
/// `KernelTerminate` runs once the server has released the response body
/// (after its last frame, or when the client went away), so the kernel must
/// be the outermost service.
///
/// With a stopwatch ([`Kernel::with_stopwatch`], debug mode), the kernel
/// times each request as Symfony's `TraceableEventDispatcher` does: it
/// opens a section, named by the [`StopwatchToken`] it adds to the
/// request's extensions, times each event dispatch (`kernel.request`,
/// `kernel.controller`, `kernel.exception`, `kernel.response`, category
/// `section`) and each listener (named after its type, category
/// `event_listener`), and the controller (`controller`, category
/// `section`, until `kernel.response`). `kernel.terminate` reopens the
/// section. The request runs in a scope of its own
/// ([`Stopwatch::open_scope`]), so concurrent requests keep their sections
/// apart, and the scope is closed once the request is over (after
/// `kernel.terminate`, or with the response when nothing listens to it):
/// the request's sections leave the stopwatch, as on Symfony's
/// `kernel.reset`. Without a stopwatch, nothing is timed.
pub struct Kernel<S> {
    inner: S,
    dispatcher: Arc<EventDispatcher>,
    terminations: Terminations,
    stopwatch: Option<Arc<Stopwatch>>,
}

/// Names the stopwatch section of a request, as Symfony's
/// `_stopwatch_token` request attribute: `Stopwatch::section_events`
/// returns the request's events under it until the request is over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopwatchToken(String);

impl StopwatchToken {
    /// A token no other request of this process has.
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(format!("{:06x}", NEXT.fetch_add(1, Ordering::Relaxed)))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<S> Kernel<S> {
    pub fn new(inner: S, dispatcher: EventDispatcher) -> Self {
        Self {
            inner,
            dispatcher: Arc::new(dispatcher),
            terminations: Terminations::default(),
            stopwatch: None,
        }
    }

    /// Times every request with `stopwatch`: the debug mode.
    pub fn with_stopwatch(mut self, stopwatch: Arc<Stopwatch>) -> Self {
        self.stopwatch = Some(stopwatch);
        self
    }

    /// The `KernelTerminate` listeners of this kernel and its clones that
    /// are still pending or running.
    pub fn terminations(&self) -> Terminations {
        self.terminations.clone()
    }
}

impl<S: Clone> Clone for Kernel<S> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            dispatcher: Arc::clone(&self.dispatcher),
            terminations: self.terminations.clone(),
            stopwatch: self.stopwatch.clone(),
        }
    }
}

impl<S> Service<Request> for Kernel<S>
where
    S: Service<Request, Response = Response> + Clone + Send + 'static,
    S::Future: Send,
    S::Error: IntoKernelError,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let inner = self.inner.clone();
        let dispatcher = Arc::clone(&self.dispatcher);
        let terminations = self.terminations.clone();
        let stopwatch = self.stopwatch.clone();
        Box::pin(async move {
            let response = match &stopwatch {
                Some(timer) => {
                    // Closed, which drops the request's sections, once
                    // the last of this and the termination's copy is gone.
                    let scope = Arc::new(timer.open_scope());
                    let timing = Some((timer, Arc::clone(&scope)));
                    let handled = handle(dispatcher, terminations, inner, request, timing);
                    scope.run(handled).await
                }
                None => handle(dispatcher, terminations, inner, request, None).await,
            };
            Ok(response)
        })
    }
}

async fn handle<S>(
    dispatcher: Arc<EventDispatcher>,
    terminations: Terminations,
    mut inner: S,
    mut request: Request,
    timing: Option<(&Arc<Stopwatch>, Arc<StopwatchScope>)>,
) -> Response
where
    S: Service<Request, Response = Response>,
    S::Error: IntoKernelError,
{
    let timer = timing.as_ref().map(|(stopwatch, _)| &***stopwatch);
    let token = timer.map(|timer| {
        let token = StopwatchToken::next();
        request.extensions_mut().insert(token.clone());
        // Opening a new section at the scope's root cannot fail.
        let _ = timer.open_section(None);
        token
    });
    let mut event = KernelRequest {
        request,
        response: None,
    };
    dispatcher
        .dispatch_timed(&mut event, "kernel.request", timer)
        .await;
    let KernelRequest { request, response } = event;

    let (parts, response) = match response {
        Some(response) => (request.into_parts().0, response),
        None => {
            let mut event = KernelController { request };
            dispatcher
                .dispatch_timed(&mut event, "kernel.controller", timer)
                .await;
            if let Some(timer) = timer {
                timer.start("controller", "section");
            }
            let (parts, body) = event.request.into_parts();
            let request = Request::from_parts(parts.clone(), body);
            let ready = poll_fn(|cx| inner.poll_ready(cx))
                .await
                .map_err(IntoKernelError::into_kernel_error);
            let outcome = match ready {
                Ok(()) => inner
                    .call(request)
                    .await
                    .map_err(IntoKernelError::into_kernel_error),
                Err(error) => Err(error),
            };
            let response = match outcome {
                Ok(mut response) => match response.extensions_mut().remove::<KernelError>() {
                    Some(error) => {
                        on_exception(&dispatcher, &parts, error, Some(response), timer).await
                    }
                    None => response,
                },
                Err(error) => on_exception(&dispatcher, &parts, error, None, timer).await,
            };
            (parts, response)
        }
    };

    if let Some(timer) = timer {
        // Started only when the controller ran.
        let _ = timer.stop("controller");
    }
    let mut event = KernelResponse {
        request: parts,
        response,
    };
    dispatcher
        .dispatch_timed(&mut event, "kernel.response", timer)
        .await;
    let KernelResponse {
        request: parts,
        response,
    } = event;
    let timing = timing.zip(token).map(|((stopwatch, scope), token)| {
        // The section this function opened, still the current one.
        let _ = stopwatch.stop_section(token.as_str());
        (Arc::clone(stopwatch), scope, token)
    });

    if !dispatcher.has_listeners::<KernelTerminate>() {
        return response;
    }
    let (response_parts, body) = response.into_parts();
    let terminate = KernelTerminate {
        request: parts,
        response: response_parts.clone(),
    };
    let body = TerminateOnDrop {
        inner: body,
        termination: Some(Termination::new(
            dispatcher,
            terminate,
            &terminations,
            timing,
        )),
    };
    Response::from_parts(response_parts, Body::new(body))
}

async fn on_exception(
    dispatcher: &EventDispatcher,
    request: &request::Parts,
    error: KernelError,
    failed: Option<Response>,
    timer: Option<&Stopwatch>,
) -> Response {
    let mut event = KernelException {
        request: request.clone(),
        error,
        response: None,
    };
    dispatcher
        .dispatch_timed(&mut event, "kernel.exception", timer)
        .await;
    if let Some(response) = event.response {
        return response;
    }
    let Some(failed) = failed else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
    };
    // Keeps the headers that layers inside the kernel set on the failed
    // response, such as a Set-Cookie that clears a session.
    let (mut parts, _) = failed.into_parts();
    parts.status = StatusCode::INTERNAL_SERVER_ERROR;
    // Headers that described the failed body would misdescribe this one.
    for header in [
        CONTENT_DISPOSITION,
        CONTENT_ENCODING,
        CONTENT_LANGUAGE,
        CONTENT_LENGTH,
        CONTENT_LOCATION,
        CONTENT_RANGE,
        ETAG,
        LAST_MODIFIED,
        TRANSFER_ENCODING,
    ] {
        parts.headers.remove(header);
    }
    parts.headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    Response::from_parts(parts, Body::from("Internal Server Error"))
}

/// [`Layer`] that wraps a service in a [`Kernel`].
#[derive(Clone)]
pub struct KernelLayer {
    dispatcher: Arc<EventDispatcher>,
    terminations: Terminations,
    stopwatch: Option<Arc<Stopwatch>>,
}

impl KernelLayer {
    pub fn new(dispatcher: EventDispatcher) -> Self {
        Self {
            dispatcher: Arc::new(dispatcher),
            terminations: Terminations::default(),
            stopwatch: None,
        }
    }

    /// The kernels this layer builds time every request with `stopwatch`.
    pub fn with_stopwatch(mut self, stopwatch: Arc<Stopwatch>) -> Self {
        self.stopwatch = Some(stopwatch);
        self
    }

    /// The `KernelTerminate` listeners of every kernel this layer built that
    /// are still pending or running.
    pub fn terminations(&self) -> Terminations {
        self.terminations.clone()
    }
}

impl<S> Layer<S> for KernelLayer {
    type Service = Kernel<S>;

    fn layer(&self, inner: S) -> Kernel<S> {
        Kernel {
            inner,
            dispatcher: Arc::clone(&self.dispatcher),
            terminations: self.terminations.clone(),
            stopwatch: self.stopwatch.clone(),
        }
    }
}
