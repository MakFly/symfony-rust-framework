//! HTTP kernel and its events: KernelRequest, KernelController, KernelResponse, KernelException, KernelTerminate (US-2.4, DEV-SFR-9).
//!
//! [`Kernel`] wraps any tower service (an axum `Router` for example) as the
//! controller and dispatches the kernel events around each request, in
//! Symfony's order: `KernelRequest`, `KernelController`, the controller,
//! `KernelException` on error, `KernelResponse`, and `KernelTerminate` once
//! the server has released the response body.

mod dispatcher;
mod error;
mod events;
mod kernel;
mod terminate;

pub use dispatcher::{BoxFuture, Event, EventDispatcher, Listener};
pub use error::{IntoKernelError, KernelError};
pub use events::{
    KernelController, KernelException, KernelRequest, KernelResponse, KernelTerminate,
};
pub use kernel::{Kernel, KernelLayer};
pub use symfony_http_kernel_macros::listener;
pub use terminate::Terminations;
