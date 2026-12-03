//! HTTP kernel and its events: KernelRequest, KernelController, KernelResponse, KernelException, KernelTerminate (US-2.4, DEV-SFR-9); stopwatch timing in debug mode (US-11.5, DEV-SFR-79).
//!
//! [`Kernel`] wraps any tower service (an axum `Router` for example) as the
//! controller and dispatches the kernel events around each request, in
//! Symfony's order: `KernelRequest`, `KernelController`, the controller,
//! `KernelException` on error, `KernelResponse`, and `KernelTerminate` once
//! the server has released the response body.
//!
//! In debug mode, [`Kernel::with_stopwatch`] times each request in a
//! stopwatch section: the event dispatches, each listener and the
//! controller, as Symfony's `TraceableEventDispatcher`.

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
pub use kernel::{Kernel, KernelLayer, StopwatchToken};
pub use symfony_http_kernel_macros::listener;
pub use terminate::Terminations;
