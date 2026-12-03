//! Review finding 1 (DEV-SFR-10): production logs carry the error class, the
//! panic location and a correlation id, never the message; `Debug` hides the
//! source. Alone in its binary: the tracing interest cache is process-wide
//! and races with tests that log on other threads.

use std::io;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::routing::get;
use symfony_error::{Error, ProblemLayer};
use tower::ServiceExt;

#[derive(Debug)]
struct LoadFailed;

impl std::fmt::Display for LoadFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("could not load user 42 from 10.0.0.5")
    }
}

impl std::error::Error for LoadFailed {}

async fn failing() -> Result<&'static str, Error> {
    Err(LoadFailed)?
}

async fn panicking() -> &'static str {
    panic!("index out of bounds in invoice 7")
}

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

impl LogBuffer {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

async fn send(debug: bool, uri: &str) {
    let router = Router::new()
        .route("/error", get(failing))
        .route("/panic", get(panicking))
        .layer(ProblemLayer::new(debug));
    let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
    router.oneshot(request).await.unwrap();
}

#[tokio::test]
async fn prod_logs_and_debug_output_never_carry_the_error_text() {
    let logs = LogBuffer::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    send(false, "/error").await;
    send(false, "/panic").await;
    let prod = logs.text();
    assert!(prod.contains("error.id="), "{prod}");
    assert!(prod.contains("logs::LoadFailed"), "{prod}");
    assert!(prod.contains("panic.location="), "{prod}");
    for secret in ["could not load", "10.0.0.5", "invoice 7"] {
        assert!(!prod.contains(secret), "{secret} leaked in {prod}");
    }

    send(true, "/error").await;
    assert!(logs.text().contains("could not load user 42"));

    let debug = format!("{:?}", Error::from(LoadFailed));
    assert!(!debug.contains("could not load"), "{debug}");
}
