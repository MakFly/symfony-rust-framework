//! One test per acceptance criterion of US-2.4 (DEV-SFR-9).

use std::convert::Infallible;
use std::fmt;
use std::future::{Ready, poll_fn};
use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::map_response;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::serve::Listener;
use symfony_http_kernel::{
    EventDispatcher, Kernel, KernelController, KernelError, KernelException, KernelListener,
    KernelRequest, KernelTerminate, listener,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::Notify;
use tokio::time::timeout;
use tower::{BoxError, Service, ServiceExt as _, service_fn};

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

/// Hands the server one in-memory connection, then no more.
struct OneConnection(Option<DuplexStream>);

impl Listener for OneConnection {
    type Io = DuplexStream;
    type Addr = ();

    async fn accept(&mut self) -> (DuplexStream, ()) {
        match self.0.take() {
            Some(io) => (io, ()),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<()> {
        Ok(())
    }
}

const BODY_LENGTH: usize = 64;

async fn read_body_up_to(client: &mut DuplexStream, received: &mut Vec<u8>, length: usize) {
    loop {
        let head = received.windows(4).position(|window| window == b"\r\n\r\n");
        if head.is_some_and(|head| received.len() - (head + 4) >= length) {
            return;
        }
        let mut chunk = [0; 64];
        let read = client.read(&mut chunk).await.unwrap();
        assert_ne!(read, 0, "connection closed early");
        received.extend_from_slice(&chunk[..read]);
    }
}

#[tokio::test]
async fn terminate_runs_after_the_response_is_sent() {
    // A 4-byte pipe: the server cannot finish writing the response before
    // the client has read nearly all of it.
    let (mut client, server_io) = tokio::io::duplex(4);
    let router = Router::new().route("/", get(|| async { "x".repeat(BODY_LENGTH) }));
    let kernel = Kernel::new(router, EventDispatcher::new().listen(on_terminate));
    let listener = KernelListener::new(OneConnection(Some(server_io)));
    let server = tokio::spawn(axum::serve(listener, kernel).into_future());

    client
        .write_all(b"GET / HTTP/1.1\r\nHost: test\r\n\r\n")
        .await
        .unwrap();
    let mut received = Vec::new();
    let step = Duration::from_secs(5);
    timeout(
        step,
        read_body_up_to(&mut client, &mut received, BODY_LENGTH - 8),
    )
    .await
    .expect("most of the body arrives");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !TERMINATE_STARTED.load(Ordering::SeqCst),
        "terminate started before the server wrote the whole response",
    );

    timeout(
        step,
        read_body_up_to(&mut client, &mut received, BODY_LENGTH),
    )
    .await
    .expect("the whole body arrives while terminate is pending");
    CLIENT_DONE.notify_one();
    timeout(step, TERMINATE_DONE.notified())
        .await
        .expect("terminate ran after the client received the response");
    server.abort();
}

static SLOW_TERMINATE_GATE: Notify = Notify::const_new();

#[listener]
async fn slow_terminate(_event: &mut KernelTerminate) {
    SLOW_TERMINATE_GATE.notified().await;
}

#[tokio::test]
async fn terminations_wait_for_running_terminate_listeners() {
    let router = Router::new().route("/", get(|| async { "ok" }));
    let kernel = Kernel::new(router, EventDispatcher::new().listen(slow_terminate));
    let terminations = kernel.terminations();
    let request = Request::builder().uri("/").body(Body::empty()).unwrap();

    drop(kernel.oneshot(request).await.unwrap());

    assert!(
        timeout(Duration::from_millis(100), terminations.wait())
            .await
            .is_err(),
        "a graceful shutdown must be able to wait for the running listener",
    );
    SLOW_TERMINATE_GATE.notify_one();
    timeout(Duration::from_secs(5), terminations.wait())
        .await
        .expect("terminations settle once the listener returns");
}

async fn clear_session(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(SET_COOKIE, HeaderValue::from_static("session=; Max-Age=0"));
    response
}

#[tokio::test]
async fn unhandled_error_keeps_headers_set_inside_the_kernel() {
    let router = Router::new()
        .route("/", get(failing_handler))
        .layer(map_response(clear_session));
    let request = Request::builder().uri("/").body(Body::empty()).unwrap();

    let response = Kernel::new(router, EventDispatcher::new())
        .oneshot(request)
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(response.headers()[SET_COOKIE], "session=; Max-Age=0");
}

#[derive(Clone)]
struct NeverReady;

impl Service<Request> for NeverReady {
    type Response = Response;
    type Error = Infallible;
    type Future = Ready<Result<Response, Infallible>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Pending
    }

    fn call(&mut self, _: Request) -> Self::Future {
        unreachable!("never ready")
    }
}

#[tokio::test]
async fn kernel_is_not_ready_while_its_controller_is_not() {
    let mut kernel = Kernel::new(NeverReady, EventDispatcher::new());

    let readiness =
        poll_fn(|cx| Poll::Ready(Service::<Request>::poll_ready(&mut kernel, cx))).await;

    assert!(readiness.is_pending());
}

#[tokio::test]
async fn box_error_service_reaches_kernel_exception() {
    let service =
        service_fn(|_: Request| async { Err::<Response, BoxError>("upstream timed out".into()) });
    let request = Request::builder().uri("/").body(Body::empty()).unwrap();

    let response = Kernel::new(service, EventDispatcher::new().listen(replace_error))
        .oneshot(request)
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&body[..], b"handled: upstream timed out");
}

#[derive(Debug)]
struct ConnectionFailed {
    #[allow(dead_code)]
    url: &'static str,
}

impl fmt::Display for ConnectionFailed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("database unreachable")
    }
}

impl std::error::Error for ConnectionFailed {}

#[test]
fn kernel_error_debug_shows_only_the_message() {
    let error = KernelError::from(ConnectionFailed {
        url: "postgres://app:not-a-real-password@db/app",
    });

    assert_eq!(format!("{error:?}"), "KernelError(database unreachable)");
}

static EVENT_NAMED_LISTENER_RAN: AtomicBool = AtomicBool::new(false);

/// Its own module: like any unit struct, `event` would turn every other
/// `event` binding of the module into a pattern.
mod named_event {
    use std::sync::atomic::Ordering;

    use symfony_http_kernel::{KernelResponse, listener};

    #[listener]
    pub async fn event(_: &mut KernelResponse) {
        super::EVENT_NAMED_LISTENER_RAN.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn listener_named_event_compiles_and_runs() {
    send(
        Router::new().route("/", get(|| async { "ok" })),
        EventDispatcher::new().listen(named_event::event),
    )
    .await;

    assert!(EVENT_NAMED_LISTENER_RAN.load(Ordering::SeqCst));
}

static UNIT_RETURN_LISTENER_RAN: AtomicBool = AtomicBool::new(false);

#[listener]
#[allow(clippy::unused_unit)]
async fn explicit_unit_return(_event: &mut KernelController) -> () {
    UNIT_RETURN_LISTENER_RAN.store(true, Ordering::SeqCst);
}

#[tokio::test]
async fn listener_with_explicit_unit_return_compiles_and_runs() {
    send(
        Router::new().route("/", get(|| async { "ok" })),
        EventDispatcher::new().listen(explicit_unit_return),
    )
    .await;

    assert!(UNIT_RETURN_LISTENER_RAN.load(Ordering::SeqCst));
}

#[test]
fn rejected_listeners_do_not_compile() {
    trybuild::TestCases::new().compile_fail("tests/ui/*.rs");
}
