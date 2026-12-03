//! Review round 2, finding 3 (DEV-SFR-10): a panic the handler catches itself
//! still gets the redacted `panic` log line from the layer's hook. Alone in
//! its binary for the same reason as `logs.rs` (process-wide tracing
//! interest cache).

use std::io;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use symfony_error::ProblemLayer;
use tower::ServiceExt;

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

async fn recovers() -> &'static str {
    let outcome = std::panic::catch_unwind(|| panic!("token=hunter2"));
    assert!(outcome.is_err());
    "recovered"
}

#[tokio::test]
async fn panic_caught_by_the_handler_is_logged_redacted() {
    let logs = LogBuffer::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let router = Router::new()
        .route("/", get(recovers))
        .layer(ProblemLayer::new(false));
    let response = router.oneshot(Request::new(Body::empty())).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("panic.location="), "{text}");
    assert!(text.contains("caught_panic_logs.rs"), "{text}");
    assert!(!text.contains("hunter2"), "{text}");
}
