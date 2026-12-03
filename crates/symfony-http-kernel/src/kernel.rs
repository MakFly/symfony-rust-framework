use std::convert::Infallible;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::Request;
use axum::http::{StatusCode, request};
use axum::response::{IntoResponse, Response};
use hyper::body::{Frame, SizeHint};
use tower::{Layer, Service};

use crate::{
    EventDispatcher, KernelController, KernelError, KernelException, KernelRequest, KernelResponse,
    KernelTerminate,
};

/// Wraps a controller service and dispatches the kernel events around each
/// request. Controller errors (the service's own error, or a [`KernelError`]
/// returned by an axum handler) go to `KernelException`; without a listener
/// that sets a response, the client gets a plain 500.
pub struct Kernel<S> {
    inner: S,
    dispatcher: Arc<EventDispatcher>,
}

impl<S> Kernel<S> {
    pub fn new(inner: S, dispatcher: EventDispatcher) -> Self {
        Self {
            inner,
            dispatcher: Arc::new(dispatcher),
        }
    }
}

impl<S: Clone> Clone for Kernel<S> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            dispatcher: Arc::clone(&self.dispatcher),
        }
    }
}

impl<S> Service<Request> for Kernel<S>
where
    S: Service<Request, Response = Response> + Clone + Send + 'static,
    S::Future: Send,
    S::Error: Into<KernelError>,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    /// Always ready: the controller's readiness is awaited inside `call`, so
    /// that its errors reach `KernelException` too.
    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let inner = self.inner.clone();
        let dispatcher = Arc::clone(&self.dispatcher);
        Box::pin(async move { Ok(handle(dispatcher, inner, request).await) })
    }
}

async fn handle<S>(dispatcher: Arc<EventDispatcher>, mut inner: S, request: Request) -> Response
where
    S: Service<Request, Response = Response>,
    S::Error: Into<KernelError>,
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
                .map_err(Into::<KernelError>::into);
            let outcome = match ready {
                Ok(()) => inner.call(request).await.map_err(Into::into),
                Err(error) => Err(error),
            };
            let response = match outcome {
                Ok(mut response) => match response.extensions_mut().remove::<KernelError>() {
                    Some(error) => on_exception(&dispatcher, &parts, error).await,
                    None => response,
                },
                Err(error) => on_exception(&dispatcher, &parts, error).await,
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
        terminate: Some((dispatcher, terminate)),
    };
    Response::from_parts(response_parts, Body::new(body))
}

async fn on_exception(
    dispatcher: &EventDispatcher,
    request: &request::Parts,
    error: KernelError,
) -> Response {
    let mut event = KernelException {
        request: request.clone(),
        error,
        response: None,
    };
    dispatcher.dispatch(&mut event).await;
    event.response.unwrap_or_else(|| {
        (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
    })
}

/// Response body that dispatches `KernelTerminate` when the server drops it,
/// which happens once the last frame was written or the client went away.
struct TerminateOnDrop {
    inner: Body,
    terminate: Option<(Arc<EventDispatcher>, KernelTerminate)>,
}

impl HttpBody for TerminateOnDrop {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for TerminateOnDrop {
    fn drop(&mut self) {
        let Some((dispatcher, mut event)) = self.terminate.take() else {
            return;
        };
        // A response dropped outside a Tokio runtime (never the case under a
        // server) has no client to have been sent to: nothing to terminate.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { dispatcher.dispatch(&mut event).await });
        }
    }
}

/// [`Layer`] that wraps a service in a [`Kernel`].
#[derive(Clone)]
pub struct KernelLayer {
    dispatcher: Arc<EventDispatcher>,
}

impl KernelLayer {
    pub fn new(dispatcher: EventDispatcher) -> Self {
        Self {
            dispatcher: Arc::new(dispatcher),
        }
    }
}

impl<S> Layer<S> for KernelLayer {
    type Service = Kernel<S>;

    fn layer(&self, inner: S) -> Kernel<S> {
        Kernel {
            inner,
            dispatcher: Arc::clone(&self.dispatcher),
        }
    }
}
