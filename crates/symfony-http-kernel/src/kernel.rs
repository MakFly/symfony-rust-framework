use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode, request};
use axum::response::{IntoResponse, Response};
use tower::{BoxError, Layer, Service};

use crate::terminate::{Connection, TerminateOnDrop, Termination, Terminations};
use crate::{
    EventDispatcher, KernelController, KernelError, KernelException, KernelRequest, KernelResponse,
    KernelTerminate,
};

/// Wraps a controller service and dispatches the kernel events around each
/// request. Controller errors (the service's own error, anything that
/// converts into `tower::BoxError`, or a [`KernelError`] returned by an axum
/// handler) go to `KernelException`; without a listener
/// that sets a response, the client gets a plain 500.
///
/// Serve it with `axum::serve(KernelListener::new(listener), kernel)` so that
/// `KernelTerminate` runs once the response is on the socket; as a plain
/// service, it runs once the response body is released.
pub struct Kernel<S> {
    inner: S,
    dispatcher: Arc<EventDispatcher>,
    terminations: Terminations,
    pub(crate) connection: Option<Connection>,
    /// Error the controller returned from `poll_ready`, answered by the next
    /// `call` through `KernelException`.
    not_ready: Option<KernelError>,
}

impl<S> Kernel<S> {
    pub fn new(inner: S, dispatcher: EventDispatcher) -> Self {
        Self {
            inner,
            dispatcher: Arc::new(dispatcher),
            terminations: Terminations::default(),
            connection: None,
            not_ready: None,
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
            connection: self.connection.clone(),
            not_ready: None,
        }
    }
}

impl<S> Service<Request> for Kernel<S>
where
    S: Service<Request, Response = Response> + Clone + Send + 'static,
    S::Future: Send,
    S::Error: Into<BoxError>,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    /// Ready when the controller is. A readiness error is not a kernel
    /// error: the next `call` answers it through `KernelException`.
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        if self.not_ready.is_none()
            && let Err(error) = ready!(self.inner.poll_ready(cx))
        {
            self.not_ready = Some(KernelError::from_boxed(error.into()));
        }
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request) -> Self::Future {
        // The readied controller serves this call; the clone waits for the
        // next `poll_ready`.
        let fresh = self.inner.clone();
        let inner = std::mem::replace(&mut self.inner, fresh);
        let ready = self.not_ready.take().map_or(Ok(()), Err);
        let context = CallContext {
            dispatcher: Arc::clone(&self.dispatcher),
            terminations: self.terminations.clone(),
            connection: self.connection.clone(),
        };
        Box::pin(async move { Ok(handle(context, inner, ready, request).await) })
    }
}

struct CallContext {
    dispatcher: Arc<EventDispatcher>,
    terminations: Terminations,
    connection: Option<Connection>,
}

async fn handle<S>(
    context: CallContext,
    mut inner: S,
    ready: Result<(), KernelError>,
    request: Request,
) -> Response
where
    S: Service<Request, Response = Response>,
    S::Error: Into<BoxError>,
{
    let dispatcher = context.dispatcher;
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
            let outcome = match ready {
                Ok(()) => inner
                    .call(request)
                    .await
                    .map_err(|error| KernelError::from_boxed(error.into())),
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
        termination: Some(Termination::new(
            dispatcher,
            terminate,
            &context.terminations,
        )),
        connection: context.connection,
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
    parts.headers.remove(CONTENT_LENGTH);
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
            connection: None,
            not_ready: None,
        }
    }
}
