use axum::extract::Request;
use axum::http::{request, response};
use axum::response::Response;

use crate::{Event, KernelError};

/// `kernel.request`: before the controller. A listener that sets a response
/// skips the controller and the remaining `KernelRequest` listeners.
pub struct KernelRequest {
    pub(crate) request: Request,
    pub(crate) response: Option<Response>,
}

impl KernelRequest {
    pub fn request(&self) -> &Request {
        &self.request
    }

    pub fn request_mut(&mut self) -> &mut Request {
        &mut self.request
    }

    /// Answers the request without calling the controller.
    pub fn set_response(&mut self, response: Response) {
        self.response = Some(response);
    }

    pub fn has_response(&self) -> bool {
        self.response.is_some()
    }
}

impl Event for KernelRequest {
    fn is_propagation_stopped(&self) -> bool {
        self.has_response()
    }
}

/// `kernel.controller`: right before the controller runs.
pub struct KernelController {
    pub(crate) request: Request,
}

impl KernelController {
    pub fn request(&self) -> &Request {
        &self.request
    }

    pub fn request_mut(&mut self) -> &mut Request {
        &mut self.request
    }
}

impl Event for KernelController {}

/// `kernel.response`: the response is final but not sent yet.
pub struct KernelResponse {
    pub(crate) request: request::Parts,
    pub(crate) response: Response,
}

impl KernelResponse {
    pub fn request(&self) -> &request::Parts {
        &self.request
    }

    pub fn response(&self) -> &Response {
        &self.response
    }

    pub fn response_mut(&mut self) -> &mut Response {
        &mut self.response
    }
}

impl Event for KernelResponse {}

/// `kernel.exception`: the controller failed. A listener that sets a
/// response replaces the default plain 500 and skips the remaining
/// `KernelException` listeners.
pub struct KernelException {
    pub(crate) request: request::Parts,
    pub(crate) error: KernelError,
    pub(crate) response: Option<Response>,
}

impl KernelException {
    pub fn request(&self) -> &request::Parts {
        &self.request
    }

    pub fn error(&self) -> &KernelError {
        &self.error
    }

    pub fn set_response(&mut self, response: Response) {
        self.response = Some(response);
    }

    pub fn has_response(&self) -> bool {
        self.response.is_some()
    }
}

impl Event for KernelException {
    fn is_propagation_stopped(&self) -> bool {
        self.has_response()
    }
}

/// `kernel.terminate`: runs once the response body has been sent (or the
/// client went away), in a task of its own.
pub struct KernelTerminate {
    pub(crate) request: request::Parts,
    pub(crate) response: response::Parts,
}

impl KernelTerminate {
    pub fn request(&self) -> &request::Parts {
        &self.request
    }

    /// The status and headers as the kernel returned them. Layers outside
    /// the kernel (compression, for example) may have changed what the
    /// client received.
    pub fn response(&self) -> &response::Parts {
        &self.response
    }
}

impl Event for KernelTerminate {}
