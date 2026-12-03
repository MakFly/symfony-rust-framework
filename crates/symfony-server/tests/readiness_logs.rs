//! Installs a global subscriber, so it stays the only test in this binary:
//! tracing caches callsite interest process-wide, and a test running on
//! another thread without a subscriber would turn these logs off.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use symfony_server::{CheckFuture, ReadinessCheck, with_probes};
use tower::ServiceExt;

struct DownDatabase;

impl ReadinessCheck for DownDatabase {
    fn name(&self) -> &str {
        "database"
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async { Err("postgres://app:s3cr3t@db is unreachable".into()) })
    }
}

/// Log writer the test reads back.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn ready_logs_the_failing_check_name_without_its_error_text() {
    let logs = Logs::default();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer({
            let logs = logs.clone();
            move || logs.clone()
        })
        .init();

    let app = with_probes(
        Router::new(),
        vec![Arc::new(DownDatabase)],
        Duration::from_secs(3),
    );
    let request = Request::get("/ready").body(Body::empty()).unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("readiness check failed"), "{logs}");
    assert!(logs.contains("database"), "{logs}");
    assert!(!logs.contains("s3cr3t"), "{logs}");
}
