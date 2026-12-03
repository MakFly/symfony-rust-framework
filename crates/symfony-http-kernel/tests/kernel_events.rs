//! One test per acceptance criterion of US-2.4 (DEV-SFR-9).

use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::Router;
use axum::ServiceExt as _;
use axum::body::{Body, Bytes, HttpBody, to_bytes};
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use hyper::body::Frame;
use symfony_http_kernel::{
    EventDispatcher, Kernel, KernelError, KernelException, KernelRequest, KernelTerminate, listener,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, oneshot};
use tokio::time::timeout;
use tower::ServiceExt as _;

async fn send(router: Router, dispatcher: EventDispatcher) -> (StatusCode, String) {
    let request = Request::builder().uri("/").body(Body::empty()).unwrap();
    let response = Kernel::new(router, dispatcher)
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

static ORDER: Mutex<Vec<&str>> = Mutex::new(Vec::new());

#[listener(priority = -5)]
async fn low(_event: &mut KernelRequest) {
    ORDER.lock().unwrap().push("low");
}

#[listener]
async fn default_first(_event: &mut KernelRequest) {
    ORDER.lock().unwrap().push("default_first");
}

#[listener(priority = 10)]
async fn high(_event: &mut KernelRequest) {
    ORDER.lock().unwrap().push("high");
}

#[listener(priority = 0)]
async fn default_second(_event: &mut KernelRequest) {
    ORDER.lock().unwrap().push("default_second");
}

#[tokio::test]
async fn listeners_run_by_descending_priority() {
    let dispatcher = EventDispatcher::new()
        .listen(low)
        .listen(default_first)
        .listen(high)
        .listen(default_second);

    send(Router::new().route("/", get(|| async { "ok" })), dispatcher).await;

    assert_eq!(
        *ORDER.lock().unwrap(),
        ["high", "default_first", "default_second", "low"],
        "descending priority, registration order for equal priorities",
    );
}

static SHORT_CIRCUITED_HANDLER_RAN: AtomicBool = AtomicBool::new(false);

#[listener(priority = 100)]
async fn deny(event: &mut KernelRequest) {
    event.set_response((StatusCode::FORBIDDEN, "denied by listener").into_response());
}

#[tokio::test]
async fn request_listener_short_circuits_the_handler() {
    let router = Router::new().route(
        "/",
        get(|| async {
            SHORT_CIRCUITED_HANDLER_RAN.store(true, Ordering::SeqCst);
            "handler"
        }),
    );

    let (status, body) = send(router, EventDispatcher::new().listen(deny)).await;

    assert_eq!(
        (status, body.as_str()),
        (StatusCode::FORBIDDEN, "denied by listener")
    );
    assert!(!SHORT_CIRCUITED_HANDLER_RAN.load(Ordering::SeqCst));
}

async fn failing_handler() -> Result<&'static str, KernelError> {
    Err(io::Error::other("database unreachable").into())
}

#[listener]
async fn replace_error(event: &mut KernelException) {
    let body = format!("handled: {}", event.error());
    event.set_response((StatusCode::SERVICE_UNAVAILABLE, body).into_response());
}

#[tokio::test]
async fn exception_listener_replaces_the_error_response() {
    let router = Router::new().route("/", get(failing_handler));

    let (status, body) = send(router, EventDispatcher::new().listen(replace_error)).await;

    assert_eq!(
        (status, body.as_str()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "handled: database unreachable"
        ),
    );
}

#[tokio::test]
async fn unhandled_error_is_a_plain_500() {
    let router = Router::new().route("/", get(failing_handler));

    let (status, body) = send(router, EventDispatcher::new()).await;

    assert_eq!(
        (status, body.as_str()),
        (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"),
    );
}

static TERMINATE_STARTED: AtomicBool = AtomicBool::new(false);
static CLIENT_DONE: Notify = Notify::const_new();
static TERMINATE_DONE: Notify = Notify::const_new();

#[listener]
async fn on_terminate(event: &mut KernelTerminate) {
    TERMINATE_STARTED.store(true, Ordering::SeqCst);
    assert_eq!(event.response().status, StatusCode::OK);
    // Waits for the client to hold the whole body: a kernel that delayed the
    // response until terminate listeners finish would time the test out.
    CLIENT_DONE.notified().await;
    TERMINATE_DONE.notify_one();
}

/// Sends "first", then "last" once `release` fires.
struct GatedBody {
    first: Option<Bytes>,
    release: Option<oneshot::Receiver<()>>,
}

impl HttpBody for GatedBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if let Some(first) = self.first.take() {
            return Poll::Ready(Some(Ok(Frame::data(first))));
        }
        let Some(release) = self.release.as_mut() else {
            return Poll::Ready(None);
        };
        ready!(Pin::new(release).poll(cx)).unwrap();
        self.release = None;
        Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b"last")))))
    }
}

async fn read_until(stream: &mut TcpStream, received: &mut Vec<u8>, needle: &[u8]) {
    while !received
        .windows(needle.len())
        .any(|window| window == needle)
    {
        let mut chunk = [0; 1024];
        let read = stream.read(&mut chunk).await.unwrap();
        assert_ne!(read, 0, "connection closed before {needle:?}");
        received.extend_from_slice(&chunk[..read]);
    }
}

#[tokio::test]
async fn terminate_runs_after_the_response_is_sent() {
    let (release_tx, release_rx) = oneshot::channel();
    let release_rx = Arc::new(Mutex::new(Some(release_rx)));
    let router = Router::new().route(
        "/",
        get(move || async move {
            Response::new(Body::new(GatedBody {
                first: Some(Bytes::from_static(b"first")),
                release: release_rx.lock().unwrap().take(),
            }))
        }),
    );
    let kernel = Kernel::new(router, EventDispatcher::new().listen(on_terminate));
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = tcp.local_addr().unwrap();
    let server = tokio::spawn(axum::serve(tcp, kernel.into_make_service()).into_future());

    let mut stream = TcpStream::connect(address).await.unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut received = Vec::new();
    let step = Duration::from_secs(5);
    timeout(step, read_until(&mut stream, &mut received, b"first"))
        .await
        .expect("the first chunk arrives");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !TERMINATE_STARTED.load(Ordering::SeqCst),
        "terminate started while the body was still being sent",
    );

    release_tx.send(()).unwrap();
    timeout(step, stream.read_to_end(&mut received))
        .await
        .expect("the whole body arrives while terminate is pending")
        .unwrap();
    let received = String::from_utf8(received).unwrap();
    assert!(received.ends_with("last\r\n0\r\n\r\n"), "{received}");

    CLIENT_DONE.notify_one();
    timeout(step, TERMINATE_DONE.notified())
        .await
        .expect("terminate ran after the client received the response");
    server.abort();
}

#[test]
fn listener_on_a_non_event_type_does_not_compile() {
    trybuild::TestCases::new().compile_fail("tests/ui/*.rs");
}
