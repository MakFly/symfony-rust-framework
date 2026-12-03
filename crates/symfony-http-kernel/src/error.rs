use std::error::Error;
use std::fmt;
use std::sync::Arc;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

/// An error raised by a controller, handed to the `KernelException`
/// listeners.
///
/// Handlers return `Result<T, KernelError>` and use `?` on any error type.
/// As a response it is a bare 500 that carries the error to the
/// [`Kernel`](crate::Kernel), which turns it into a `KernelException` event.
#[derive(Clone)]
pub struct KernelError(Arc<dyn Error + Send + Sync + 'static>);

impl KernelError {
    pub fn error(&self) -> &(dyn Error + Send + Sync + 'static) {
        &*self.0
    }
}

impl<E: Error + Send + Sync + 'static> From<E> for KernelError {
    fn from(error: E) -> Self {
        Self(Arc::new(error))
    }
}

impl fmt::Debug for KernelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, formatter)
    }
}

impl fmt::Display for KernelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, formatter)
    }
}

impl IntoResponse for KernelError {
    fn into_response(self) -> Response {
        let mut response = StatusCode::INTERNAL_SERVER_ERROR.into_response();
        response.extensions_mut().insert(self);
        response
    }
}
