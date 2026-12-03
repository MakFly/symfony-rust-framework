use std::convert::Infallible;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{
    CONTENT_DISPOSITION, CONTENT_ENCODING, CONTENT_LANGUAGE, CONTENT_LENGTH, CONTENT_LOCATION,
    CONTENT_RANGE, CONTENT_TYPE, ETAG, LAST_MODIFIED, TRANSFER_ENCODING,
};
use axum::http::{HeaderValue, StatusCode, request};
use axum::response::{IntoResponse, Response};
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
pub struct Kernel<S> {
    inner: S,
    dispatcher: Arc<EventDispatcher>,
    terminations: Terminations,
}

impl<S> Kernel<S> {
    pub fn new(inner: S, dispatcher: EventDispatcher) -> Self {
        Self {
            inner,
            dispatcher: Arc::new(dispatcher),
            terminations: Terminations::default(),
        }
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
        Box::pin(async move { Ok(handle(dispatcher, terminations, inner, request).await) })
    }
}

async fn handle<S>(
    dispatcher: Arc<EventDispatcher>,
    terminations: Terminations,
    mut inner: S,
    request: Request,
) -> Response
where
    S: Service<Request, Response = Response>,
    S::Error: IntoKernelError,
{
    let mut event = KernelRequest {
        request,
        response: None,
    };
    dispatcher.dispatch(&mut event).await;
    let KernelRequest { request, response } = event;

    let (parts, response) = match response {
        Some(response) => (request.into_parts().0, response),
        None => {
            let mut event = KernelController { request };
            dispatcher.dispatch(&mut event).await;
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
                    Some(error) => on_exception(&dispatcher, &parts, error, Some(response)).await,
                    None => response,
                },
                Err(error) => on_exception(&dispatcher, &parts, error, None).await,
            };
            (parts, response)
        }
    };

    let mut event = KernelResponse {
        request: parts,
        response,
    };
    dispatcher.dispatch(&mut event).await;
    let KernelResponse {
        request: parts,
        response,
    } = event;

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
        termination: Some(Termination::new(dispatcher, terminate, &terminations)),
    };
    Response::from_parts(response_parts, Body::new(body))
}

async fn on_exception(
    dispatcher: &EventDispatcher,
    request: &request::Parts,
    error: KernelError,
    failed: Option<Response>,
) -> Response {
    let mut event = KernelException {
        request: request.clone(),
        error,
        response: None,
    };
    dispatcher.dispatch(&mut event).await;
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
}

impl KernelLayer {
    pub fn new(dispatcher: EventDispatcher) -> Self {
        Self {
            dispatcher: Arc::new(dispatcher),
            terminations: Terminations::default(),
        }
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
        }
    }
}
