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
use symfony_http_kernel::{EventDispatcher, Kernel};
use symfony_profiler::{
    DataCollector, FileProfilerStorage, ProfileHandle, Profiler, ProfilerStorage,
    RequestDataCollector,
};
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
    let clock: Arc<dyn Clock> = Arc::new(MockClock::new(UNIX_EPOCH + Duration::from_secs(1)));
    let stopwatch = Arc::new(Stopwatch::new(Arc::clone(&clock)));
    let collectors: Vec<Arc<dyn DataCollector>> = vec![Arc::new(RequestDataCollector)];
    let profiler = Arc::new(Profiler::new(
        storage,
        collectors,
        Arc::clone(&stopwatch),
        clock,
        true,
    ));
    let router = Router::new().route("/", get(|| async { "ok" }));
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
