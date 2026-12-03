//! One test per acceptance criterion of US-2.4 (DEV-SFR-9).

use std::convert::Infallible;
use std::fmt;
use std::future::{Future, Ready, ready as ready_future};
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
use axum::http::header::{CONTENT_ENCODING, CONTENT_TYPE, SET_COOKIE};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::map_response;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use hyper::body::Frame;
use symfony_http_kernel::{
    EventDispatcher, Kernel, KernelController, KernelError, KernelException, KernelRequest,
    KernelTerminate, listener,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, oneshot};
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

/// The contract: terminate runs once the server has released the body, so
/// not while the body is still streaming, and without holding the response.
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
        .write_all(b"GET / HTTP/1.1\r\nHost: test\r\n\r\n")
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
    timeout(step, read_until(&mut stream, &mut received, b"0\r\n\r\n"))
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

async fn gzip_error_page(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    response
}

#[tokio::test]
async fn unhandled_error_drops_headers_describing_the_failed_body() {
    let router = Router::new()
        .route("/", get(failing_handler))
        .layer(map_response(gzip_error_page));
    let request = Request::builder().uri("/").body(Body::empty()).unwrap();

    let response = Kernel::new(router, EventDispatcher::new())
        .oneshot(request)
        .await
        .unwrap();

    assert!(!response.headers().contains_key(CONTENT_ENCODING));
    assert_eq!(
        response.headers()[CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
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
async fn request_listener_answers_while_the_controller_is_not_ready() {
    let request = Request::builder().uri("/").body(Body::empty()).unwrap();

    let response = timeout(
        Duration::from_secs(5),
        Kernel::new(NeverReady, EventDispatcher::new().listen(deny)).oneshot(request),
    )
    .await
    .expect("the listener's response does not wait for the controller")
    .unwrap();

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[derive(Clone)]
struct RefusesReadiness;

impl Service<Request> for RefusesReadiness {
    type Response = Response;
    type Error = io::Error;
    type Future = Ready<Result<Response, io::Error>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        Poll::Ready(Err(io::Error::other("pool exhausted")))
    }

    fn call(&mut self, _: Request) -> Self::Future {
        panic!("called after refusing readiness")
    }
}

#[tokio::test]
async fn readiness_error_reaches_kernel_exception_without_calling_the_controller() {
    let request = Request::builder().uri("/").body(Body::empty()).unwrap();

    let response = Kernel::new(
        RefusesReadiness,
        EventDispatcher::new().listen(replace_error),
    )
    .oneshot(request)
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&body[..], b"handled: pool exhausted");
}

#[tokio::test]
async fn kernel_error_service_reaches_kernel_exception() {
    let service = service_fn(|_: Request| {
        ready_future(Err::<Response, KernelError>(
            io::Error::other("quota exceeded").into(),
        ))
    });
    let request = Request::builder().uri("/").body(Body::empty()).unwrap();

    let response = Kernel::new(service, EventDispatcher::new().listen(replace_error))
        .oneshot(request)
        .await
        .unwrap();

    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&body[..], b"handled: quota exceeded");
}

#[tokio::test]
async fn kernel_ready_then_call_compiles() {
    let mut kernel = Kernel::new(
        Router::new().route("/", get(|| async { "ok" })),
        EventDispatcher::new(),
    );
    let request = Request::builder().uri("/").body(Body::empty()).unwrap();

    let response = kernel.ready().await.unwrap().call(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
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
    url: &'static str,
}

/// Both its `Debug` and its message hold the URL.
impl fmt::Display for ConnectionFailed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "cannot reach {}", self.url)
    }
}

impl std::error::Error for ConnectionFailed {}

#[test]
fn kernel_error_debug_shows_only_the_type() {
    let error = KernelError::from(ConnectionFailed {
        url: "postgres://app:not-a-real-password@db/app",
    });

    assert_eq!(
        format!("{error:?}"),
        r#"KernelError { type: "kernel_events::ConnectionFailed", .. }"#,
    );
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
