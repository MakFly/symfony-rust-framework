//! When `KernelTerminate` runs: once the server has written the whole
//! response to the socket.

use std::convert::Infallible;
use std::future::{Ready, ready};
use std::io::{self, IoSlice};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use axum::body::{Body, Bytes, HttpBody};
use axum::serve::{IncomingStream, Listener};
use hyper::body::{Frame, SizeHint};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::Notify;
use tower::Service;

use crate::{EventDispatcher, Kernel, KernelTerminate};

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
    /// Await it after the server has stopped accepting connections.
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
}

impl Termination {
    pub(crate) fn new(
        dispatcher: Arc<EventDispatcher>,
        event: KernelTerminate,
        terminations: &Terminations,
    ) -> Self {
        Self {
            dispatcher,
            event,
            in_flight: terminations.start(),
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
                } = self;
                dispatcher.dispatch(&mut event).await;
                drop(in_flight);
            });
        }
    }
}

/// The terminations of one connection, fired by its [`KernelIo`].
#[derive(Clone, Default)]
pub(crate) struct Connection(Arc<Mutex<Vec<Queued>>>);

struct Queued {
    /// Bytes were written to the socket after the body was released, so the
    /// next successful flush covers the end of this response.
    written: bool,
    termination: Termination,
}

impl Connection {
    fn queue(&self, termination: Termination) {
        self.0.lock().unwrap().push(Queued {
            written: false,
            termination,
        });
    }

    fn written(&self) {
        for queued in self.0.lock().unwrap().iter_mut() {
            queued.written = true;
        }
    }

    fn flushed(&self) {
        let flushed: Vec<Queued> = {
            let mut queue = self.0.lock().unwrap();
            let (flushed, waiting) = queue.drain(..).partition(|queued| queued.written);
            *queue = waiting;
            flushed
        };
        for queued in flushed {
            queued.termination.spawn();
        }
    }

    fn closed(&self) {
        let queue = std::mem::take(&mut *self.0.lock().unwrap());
        for queued in queue {
            queued.termination.spawn();
        }
    }
}

/// Response body that hands its `KernelTerminate` dispatch over when the
/// server releases it, after its last frame or when the client went away.
pub(crate) struct TerminateOnDrop {
    pub(crate) inner: Body,
    pub(crate) termination: Option<Termination>,
    pub(crate) connection: Option<Connection>,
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
        let Some(termination) = self.termination.take() else {
            return;
        };
        match &self.connection {
            // Served through a KernelListener: wait until the socket took
            // the rest of the response.
            Some(connection) => connection.queue(termination),
            // Called as a plain service (tests, oneshot): nothing more is
            // written after the body is released.
            None => termination.spawn(),
        }
    }
}

/// Wraps an axum [`Listener`] so that `KernelTerminate` runs only once the
/// whole response was written to the socket. Serve the kernel itself with
/// it: `axum::serve(KernelListener::new(tcp), kernel)`.
pub struct KernelListener<L> {
    inner: L,
}

impl<L> KernelListener<L> {
    pub fn new(inner: L) -> Self {
        Self { inner }
    }
}

impl<L: Listener> Listener for KernelListener<L> {
    type Io = KernelIo<L::Io>;
    type Addr = L::Addr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (inner, address) = self.inner.accept().await;
        let io = KernelIo {
            inner,
            connection: Connection::default(),
        };
        (io, address)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

/// A connection accepted by a [`KernelListener`]: fires the queued
/// terminations after the flush that follows their response's last bytes.
pub struct KernelIo<I> {
    inner: I,
    connection: Connection,
}

impl<I: AsyncRead + Unpin> AsyncRead for KernelIo<I> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<I: AsyncWrite + Unpin> AsyncWrite for KernelIo<I> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(1..)) = written {
            self.connection.written();
        }
        written
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        if let Poll::Ready(Ok(1..)) = written {
            self.connection.written();
        }
        written
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let flushed = Pin::new(&mut self.inner).poll_flush(cx);
        if let Poll::Ready(Ok(())) = flushed {
            self.connection.flushed();
        }
        flushed
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl<I> Drop for KernelIo<I> {
    fn drop(&mut self) {
        self.connection.closed();
    }
}

/// Makes the kernel servable by `axum::serve` over a [`KernelListener`]:
/// each connection gets a kernel bound to it.
impl<S, L> Service<IncomingStream<'_, KernelListener<L>>> for Kernel<S>
where
    S: Clone,
    L: Listener,
{
    type Response = Kernel<S>;
    type Error = Infallible;
    type Future = Ready<Result<Kernel<S>, Infallible>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, stream: IncomingStream<'_, KernelListener<L>>) -> Self::Future {
        let mut kernel = self.clone();
        kernel.connection = Some(stream.io().connection.clone());
        ready(Ok(kernel))
    }
}
