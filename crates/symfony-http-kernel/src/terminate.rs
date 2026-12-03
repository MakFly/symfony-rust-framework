//! When `KernelTerminate` runs: once the server has released the response
//! body, after its last frame or when the client went away.

use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};

use axum::body::{Body, Bytes, HttpBody};
use hyper::body::{Frame, SizeHint};
use tokio::sync::Notify;

use symfony_stopwatch::{Stopwatch, StopwatchScope};

use crate::{EventDispatcher, KernelTerminate, StopwatchToken};

/// The `KernelTerminate` listeners still running, so that a graceful
/// shutdown can wait for them.
#[derive(Clone, Default)]
pub struct Terminations(Arc<TerminationsState>);

#[derive(Default)]
struct TerminationsState {
    running: AtomicUsize,
    idle: Notify,
}

impl Terminations {
    /// Resolves once no `KernelTerminate` dispatch is pending or running.
    /// Await it once the server has finished serving (after a graceful
    /// shutdown has closed every connection): a request still in its
    /// controller has no termination registered yet.
    pub async fn wait(&self) {
        loop {
            let mut idle = pin!(self.0.idle.notified());
            idle.as_mut().enable();
            if self.0.running.load(Ordering::SeqCst) == 0 {
                return;
            }
            idle.await;
        }
    }

    fn start(&self) -> InFlight {
        self.0.running.fetch_add(1, Ordering::SeqCst);
        InFlight(self.clone())
    }
}

struct InFlight(Terminations);

impl Drop for InFlight {
    fn drop(&mut self) {
        if self.0.0.running.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.0.idle.notify_waiters();
        }
    }
}

/// A `KernelTerminate` dispatch waiting for its response to be sent.
pub(crate) struct Termination {
    dispatcher: Arc<EventDispatcher>,
    event: KernelTerminate,
    in_flight: InFlight,
    /// The stopwatch, the request's scope and its section, in debug mode.
    timing: Option<(Arc<Stopwatch>, Arc<StopwatchScope>, StopwatchToken)>,
}

impl Termination {
    pub(crate) fn new(
        dispatcher: Arc<EventDispatcher>,
        event: KernelTerminate,
        terminations: &Terminations,
        timing: Option<(Arc<Stopwatch>, Arc<StopwatchScope>, StopwatchToken)>,
    ) -> Self {
        Self {
            dispatcher,
            event,
            in_flight: terminations.start(),
            timing,
        }
    }

    fn spawn(self) {
        // Without a Tokio runtime (a response dropped outside any server)
        // nothing was sent: dropping the termination only releases it.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let Termination {
                    dispatcher,
                    mut event,
                    in_flight,
                    timing,
                } = self;
                match timing {
                    // Reopens the request's section, as Symfony does.
                    Some((stopwatch, scope, token)) => {
                        scope
                            .run(async {
                                let reopened = stopwatch.open_section(Some(token.as_str()));
                                dispatcher
                                    .dispatch_timed(
                                        &mut event,
                                        "kernel.terminate",
                                        Some(&stopwatch),
                                    )
                                    .await;
                                if reopened.is_ok() {
                                    let _ = stopwatch.stop_section(token.as_str());
                                }
                            })
                            .await
                    }
                    None => dispatcher.dispatch(&mut event).await,
                }
                drop(in_flight);
            });
        }
    }
}

/// Response body that starts its `KernelTerminate` dispatch when the server
/// releases it, after its last frame or when the client went away.
pub(crate) struct TerminateOnDrop {
    pub(crate) inner: Body,
    pub(crate) termination: Option<Termination>,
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
        if let Some(termination) = self.termination.take() {
            termination.spawn();
        }
    }
}
