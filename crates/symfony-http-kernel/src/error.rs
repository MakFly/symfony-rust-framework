use std::any::type_name;
use std::error::Error;
use std::fmt;
use std::sync::Arc;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use tower::BoxError;

/// An error raised by a controller, handed to the `KernelException`
/// listeners.
///
/// Handlers return `Result<T, KernelError>` and use `?` on any error type.
/// As a response it is a bare 500 that carries the error to the
/// [`Kernel`](crate::Kernel), which turns it into a `KernelException` event.
#[derive(Clone)]
pub struct KernelError {
    error: Arc<dyn Error + Send + Sync + 'static>,
    type_name: &'static str,
}

impl KernelError {
    pub fn error(&self) -> &(dyn Error + Send + Sync + 'static) {
        &*self.error
    }

    /// The Rust type of the error, as it was converted: what a profiler
    /// shows as the exception's class.
    pub fn type_name(&self) -> &'static str {
        self.type_name
    }
}

impl<E: Error + Send + Sync + 'static> From<E> for KernelError {
    fn from(error: E) -> Self {
        Self {
            error: Arc::new(error),
            type_name: type_name::<E>(),
        }
    }
}

/// Shows the error's type only: its `Debug` or its message may hold a
/// secret (a connection URL with credentials, a signed URL). Format the
/// error itself with `{}` or [`KernelError::error`] to log it on purpose.
impl fmt::Debug for KernelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KernelError")
            .field("type", &self.type_name)
            .finish_non_exhaustive()
    }
}

impl fmt::Display for KernelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.error, formatter)
    }
}

/// The error of a controller service: anything that converts into
/// `tower::BoxError`, or a [`KernelError`].
pub trait IntoKernelError {
    fn into_kernel_error(self) -> KernelError;
}

impl<E: Into<BoxError>> IntoKernelError for E {
    fn into_kernel_error(self) -> KernelError {
        KernelError {
            error: Arc::from(self.into()),
            type_name: type_name::<E>(),
        }
    }
}

impl IntoKernelError for KernelError {
    fn into_kernel_error(self) -> KernelError {
        self
    }
}

impl IntoResponse for KernelError {
    fn into_response(self) -> Response {
        let mut response = StatusCode::INTERNAL_SERVER_ERROR.into_response();
        response.extensions_mut().insert(self);
        response
    }
}
