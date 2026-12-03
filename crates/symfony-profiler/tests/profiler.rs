//! The profiler on a bare HTTP kernel, and its file storage (US-11.7, DEV-SFR-81).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::routing::get;
use symfony_clock::{Clock, MockClock};
use symfony_error::{Problem, ProblemLayer};
use symfony_http_kernel::{EventDispatcher, Kernel};
use symfony_profiler::{
    DataCollector, ExceptionData, ExceptionDataCollector, FileProfilerStorage, PANIC_CLASS,
    Profile, ProfileHandle, Profiler, ProfilerStorage, RequestData, RequestDataCollector,
    RouterData, RouterDataCollector,
};
use symfony_routing::{route, routes};
use symfony_stopwatch::Stopwatch;
use tower::ServiceExt as _;

fn temp_dir(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("profiler")
        .join(test);
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn kernel(storage: Arc<dyn ProfilerStorage>) -> Kernel<Router> {
    let router = Router::new().route("/", get(|| async { "ok" }));
    kernel_with(storage, router)
}

/// `router` behind a profiler with every base collector but time.
fn kernel_with(storage: Arc<dyn ProfilerStorage>, router: Router) -> Kernel<Router> {
    let clock: Arc<dyn Clock> = Arc::new(MockClock::new(UNIX_EPOCH + Duration::from_secs(1)));
    let stopwatch = Arc::new(Stopwatch::new(Arc::clone(&clock)));
    let collectors: Vec<Arc<dyn DataCollector>> = vec![
        Arc::new(RequestDataCollector),
        Arc::new(RouterDataCollector),
        Arc::new(ExceptionDataCollector),
    ];
    let profiler = Arc::new(Profiler::new(
        storage,
        collectors,
        Arc::clone(&stopwatch),
        clock,
        true,
    ));
    Kernel::new(router, profiler.subscribe(EventDispatcher::new())).with_stopwatch(stopwatch)
}

/// Log lines written by the test's subscriber.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_write_failure_is_logged_and_never_fails_the_request() {
    // A file where the profiler directory should be: every write fails.
    let dir = temp_dir("write-failure");
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    std::fs::write(&dir, "not a directory").unwrap();
    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let _default = tracing::subscriber::set_default(subscriber);

    let storage = Arc::new(FileProfilerStorage::new(&dir));
    let request = Request::builder().uri("/").body(Body::empty()).unwrap();
    let response = kernel(storage).oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    let token = response.headers()["x-debug-token"]
        .to_str()
        .unwrap()
        .to_owned();
    let handle = response
        .extensions()
        .get::<ProfileHandle>()
        .unwrap()
        .clone();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&body[..], b"ok");

    // Collected all the same, once the request is over.
    let profile = handle.profile().await.expect("collected");
    assert_eq!(profile.token(), token);
    let logged = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    assert!(
        logged.contains("ERROR") && logged.contains("the profile could not be saved"),
        "{logged}"
    );
    assert!(
        logged.contains(&format!("profiler.token={token}")),
        "{logged}"
    );
}

#[tokio::test]
async fn file_storage_lists_newest_first_and_reads_only_tokens() {
    let dir = temp_dir("storage");
    let storage = Arc::new(FileProfilerStorage::new(&dir));
    let mut tokens = Vec::new();
    for _ in 0..3 {
        let kernel = kernel(storage.clone());
        let request = Request::builder().uri("/").body(Body::empty()).unwrap();
        let response = kernel.oneshot(request).await.unwrap();
        let handle = response
            .extensions()
            .get::<ProfileHandle>()
            .unwrap()
            .clone();
        drop(response);
        tokens.push(handle.profile().await.unwrap().token().to_owned());
    }

    let found: Vec<String> = storage
        .find(2)
        .unwrap()
        .into_iter()
        .map(|p| p.token)
        .collect();
    assert_eq!(found, [tokens[2].clone(), tokens[1].clone()]);
    let profile = storage.read(&tokens[0]).unwrap().expect("stored");
    assert_eq!(profile.url(), "/");
    // A token is 6 hexadecimal digits: nothing else reaches the file system.
    std::fs::write(dir.join("secret"), "{}").unwrap();
    for token in ["../secret", "secret", "zzzzzz", ""] {
        assert!(storage.read(token).unwrap().is_none(), "{token:?}");
    }
}

/// Sends `uri` through `kernel` and returns its profile.
async fn profile_of(kernel: Kernel<Router>, uri: &str) -> Profile {
    let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
    let response = kernel.oneshot(request).await.unwrap();
    let handle = response
        .extensions()
        .get::<ProfileHandle>()
        .unwrap()
        .clone();
    drop(response);
    handle.profile().await.expect("collected")
}

#[route(GET, "/away", name = "away")]
async fn away() -> axum::response::Response {
    let mut location = axum::http::HeaderValue::from_static("/login?token=s3cr3t");
    location.set_sensitive(true);
    let mut response = axum::response::Response::new(Body::empty());
    *response.status_mut() = axum::http::StatusCode::FOUND;
    response
        .headers_mut()
        .insert(axum::http::header::LOCATION, location);
    response
}

#[tokio::test]
async fn a_sensitive_header_is_redacted_in_every_copy() {
    let storage = Arc::new(FileProfilerStorage::new(temp_dir("sensitive")));
    let profile = profile_of(kernel_with(storage, routes![away].into_router()), "/away").await;
    let router = profile.collector::<RouterData>().unwrap();
    assert!(router.redirect);
    assert_eq!(router.url.as_deref(), Some("[redacted]"));
    let request = profile.collector::<RequestData>().unwrap();
    assert_eq!(request.response_headers["location"], ["[redacted]"]);
    let stored = serde_json::to_string(&profile).unwrap();
    assert!(!stored.contains("s3cr3t"), "{stored}");
    assert!(!format!("{profile:?}").contains("s3cr3t"));
}

#[route(GET, "/crash/{id}", name = "crash")]
async fn crash() -> &'static str {
    panic!("the handler crashed")
}

#[route(GET, "/refused", name = "refused")]
async fn refused() -> Problem {
    Problem::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR).with_detail("quota exceeded")
}

#[tokio::test]
async fn a_panic_keeps_its_route_and_a_returned_problem_is_not_a_panic() {
    let app = || {
        routes![crash, refused]
            .into_router()
            .layer(ProblemLayer::new(true))
    };
    let storage: Arc<dyn ProfilerStorage> = Arc::new(FileProfilerStorage::new(temp_dir("panic")));

    let profile = profile_of(kernel_with(storage.clone(), app()), "/crash/9").await;
    let exception = profile
        .collector::<ExceptionData>()
        .unwrap()
        .exception
        .unwrap();
    assert_eq!(exception.class, PANIC_CLASS);
    assert_eq!(exception.message, "the handler crashed");
    let router = profile.collector::<RouterData>().unwrap();
    assert_eq!(router.route.as_deref(), Some("crash"));
    assert_eq!(router.params, [("id".to_owned(), "9".to_owned())]);

    let profile = profile_of(kernel_with(storage, app()), "/refused").await;
    let exception = profile
        .collector::<ExceptionData>()
        .unwrap()
        .exception
        .unwrap();
    assert_eq!(exception.class, "symfony_error::Problem");
    assert_eq!(exception.message, "quota exceeded");
    let router = profile.collector::<RouterData>().unwrap();
    assert_eq!(router.route.as_deref(), Some("refused"));
}

/// A profile of `token`, as the storage would receive it.
fn stored_profile(token: &str, url: &str) -> Profile {
    serde_json::from_value(serde_json::json!({
        "token": token, "parent": null, "ip": null, "method": "GET", "url": url,
        "time": 1, "status_code": 200, "collectors": {},
    }))
    .unwrap()
}

#[test]
fn a_token_collision_never_overwrites_the_stored_profile() {
    let storage = FileProfilerStorage::new(temp_dir("collision"));
    storage.write(&stored_profile("abc123", "/first")).unwrap();
    let error = storage
        .write(&stored_profile("abc123", "/second"))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(storage.read("abc123").unwrap().unwrap().url(), "/first");
    let listed: Vec<String> = storage
        .find(10)
        .unwrap()
        .into_iter()
        .map(|p| p.url)
        .collect();
    assert_eq!(listed, ["/first"]);
}

#[test]
fn a_torn_index_line_does_not_swallow_the_next_entry() {
    let dir = temp_dir("torn-index");
    std::fs::create_dir_all(&dir).unwrap();
    // The end of a line a full disk cut short.
    std::fs::write(dir.join("index.jsonl"), r#"{"token":"0000"#).unwrap();
    let storage = FileProfilerStorage::new(&dir);
    storage.write(&stored_profile("abc123", "/after")).unwrap();
    storage.write(&stored_profile("def456", "/last")).unwrap();
    let listed: Vec<String> = storage
        .find(10)
        .unwrap()
        .into_iter()
        .map(|p| p.url)
        .collect();
    assert_eq!(listed, ["/last", "/after"]);
}

#[test]
fn a_failed_index_append_leaves_nothing_and_a_retry_completes() {
    let dir = temp_dir("index-failure");
    // A directory where the index file goes: the first append fails.
    std::fs::create_dir_all(dir.join("index.jsonl")).unwrap();
    let storage = FileProfilerStorage::new(&dir);
    let profile = stored_profile("abc123", "/retried");
    assert!(storage.write(&profile).is_err());
    assert!(storage.read("abc123").unwrap().is_none());
    let left: Vec<_> = std::fs::read_dir(dir.join("23/c1")).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");

    std::fs::remove_dir(dir.join("index.jsonl")).unwrap();
    storage.write(&profile).unwrap();
    assert_eq!(storage.read("abc123").unwrap().unwrap().url(), "/retried");
    let listed: Vec<String> = storage
        .find(10)
        .unwrap()
        .into_iter()
        .map(|p| p.token)
        .collect();
    assert_eq!(listed, ["abc123"]);
}

/// Answers every controller error itself, before the default priority.
struct Answer;

impl symfony_http_kernel::Listener for Answer {
    type Event = symfony_http_kernel::KernelException;
    const PRIORITY: i32 = 10;

    fn handle<'a>(
        &'a self,
        event: &'a mut symfony_http_kernel::KernelException,
    ) -> symfony_http_kernel::BoxFuture<'a> {
        Box::pin(async move {
            let response = axum::response::IntoResponse::into_response((
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "try later",
            ));
            event.set_response(response);
        })
    }
}

#[tokio::test]
async fn the_error_is_recorded_even_when_a_listener_answers_it_first() {
    let clock: Arc<dyn Clock> = Arc::new(MockClock::new(UNIX_EPOCH + Duration::from_secs(1)));
    let stopwatch = Arc::new(Stopwatch::new(Arc::clone(&clock)));
    let collectors: Vec<Arc<dyn DataCollector>> = vec![Arc::new(ExceptionDataCollector)];
    let storage = Arc::new(FileProfilerStorage::new(temp_dir("answered")));
    let profiler = Arc::new(Profiler::new(
        storage,
        collectors,
        Arc::clone(&stopwatch),
        clock,
        true,
    ));
    let router = Router::new().route(
        "/",
        get(|| async {
            Err::<&str, symfony_http_kernel::KernelError>(io::Error::other("disk full").into())
        }),
    );
    let dispatcher = profiler.subscribe(EventDispatcher::new().listen(Answer));
    let kernel = Kernel::new(router, dispatcher).with_stopwatch(stopwatch);
    let profile = profile_of(kernel, "/").await;
    assert_eq!(profile.status_code(), 503);
    let exception = profile
        .collector::<ExceptionData>()
        .unwrap()
        .exception
        .unwrap();
    assert_eq!(exception.message, "disk full");
    assert_eq!(exception.status_code, 503);
}

/// As Symfony's `Request::getUri()`: the profile's URL is absolute, its host
/// from the `Host` header.
#[tokio::test]
async fn profile_url_is_absolute() {
    let storage = Arc::new(FileProfilerStorage::new(temp_dir("absolute-url")));
    let request = Request::builder()
        .uri("/page?x=1")
        .header("host", "127.0.0.1:8000")
        .body(Body::empty())
        .unwrap();
    let response = kernel(storage).oneshot(request).await.unwrap();
    let handle = response
        .extensions()
        .get::<ProfileHandle>()
        .unwrap()
        .clone();
    drop(response);
    let profile = handle.profile().await.unwrap();
    assert_eq!(profile.url(), "http://127.0.0.1:8000/page?x=1");
}
