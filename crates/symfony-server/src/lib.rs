//! HTTP serving with graceful shutdown, /health and /ready (US-11.3, DEV-SFR-65).

use std::{error::Error, future::Future, io, pin::Pin, sync::Arc};

use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use serde_json::{Value, json};
use tokio::net::TcpListener;

/// Future returned by [`ReadinessCheck::check`].
pub type CheckFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), Box<dyn Error + Send + Sync>>> + Send + 'a>>;

/// A dependency the application needs before it can take traffic, such as
/// its database. `/ready` answers 200 only when every check passes.
pub trait ReadinessCheck: Send + Sync + 'static {
    /// Name reported by `/ready` when this check fails.
    fn name(&self) -> &str;

    /// Resolves to `Err` when the dependency cannot be reached.
    fn check(&self) -> CheckFuture<'_>;
}

type Checks = Arc<[Arc<dyn ReadinessCheck>]>;

/// Routes `GET /health` (200 while the process runs) and `GET /ready`
/// (200 when every check passes, 503 with the failing check names otherwise).
pub fn probes(checks: Vec<Arc<dyn ReadinessCheck>>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .with_state(Checks::from(checks))
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn ready(State(checks): State<Checks>) -> (StatusCode, Json<Value>) {
    let mut failed = Vec::new();
    for check in checks.iter() {
        if let Err(error) = check.check().await {
            tracing::warn!(check = check.name(), %error, "readiness check failed");
            failed.push(check.name().to_owned());
        }
    }
    if failed.is_empty() {
        (StatusCode::OK, Json(json!({ "status": "ready" })))
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "unavailable", "failed": failed })),
        )
    }
}

/// Serves `app` until `shutdown` resolves. The listener is then closed, so
/// new connections are refused, and the call returns once every request in
/// flight has completed.
pub async fn serve<F>(listener: TcpListener, app: Router, shutdown: F) -> io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
}

/// Registers the SIGTERM and SIGINT (Ctrl-C) handlers now and returns a
/// future that resolves on the first of them. Registering before serving
/// means a signal sent at any later point stops the server instead of
/// killing the process. Must be called inside a Tokio runtime.
#[cfg(unix)]
pub fn shutdown_signal() -> io::Result<impl Future<Output = ()> + Send + 'static> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}
