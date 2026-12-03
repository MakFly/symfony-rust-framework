//! HTTP serving with graceful shutdown, /health and /ready (US-11.3, DEV-SFR-65).

use std::{error::Error, future::Future, io, pin::Pin, sync::Arc, time::Duration};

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

#[derive(Clone)]
struct Checks {
    checks: Arc<[Arc<dyn ReadinessCheck>]>,
    timeout: Duration,
}

/// Puts the probes in front of `app`: `GET` and `HEAD` on `/health` (200
/// while the process runs) and `/ready` (200 when every check passes, 503
/// with the failing check names otherwise) are answered here, every other
/// request goes to `app` unchanged. An `app` route for `GET /health` or
/// `GET /ready` is shadowed by the probe. Checks run concurrently and one
/// that has not answered within `timeout` fails.
pub fn with_probes(app: Router, checks: Vec<Arc<dyn ReadinessCheck>>, timeout: Duration) -> Router {
    Router::new()
        .route("/health", get(health).fallback_service(app.clone()))
        .route("/ready", get(ready).fallback_service(app.clone()))
        .fallback_service(app)
        .with_state(Checks {
            checks: checks.into(),
            timeout,
        })
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn ready(State(checks): State<Checks>) -> (StatusCode, Json<Value>) {
    let running: Vec<_> = checks
        .checks
        .iter()
        .map(|check| {
            let check = check.clone();
            let timeout = checks.timeout;
            tokio::spawn(async move { tokio::time::timeout(timeout, check.check()).await })
        })
        .collect();
    let mut failed = Vec::new();
    for (check, outcome) in checks.checks.iter().zip(running) {
        let name = check.name();
        // The error text can carry connection strings: only the debug level
        // shows it.
        match outcome.await {
            Ok(Ok(Ok(()))) => continue,
            Ok(Ok(Err(error))) => {
                tracing::warn!(check = name, "readiness check failed");
                tracing::debug!(check = name, %error, "readiness check error");
            }
            Ok(Err(_)) => tracing::warn!(check = name, "readiness check timed out"),
            Err(_) => tracing::warn!(check = name, "readiness check panicked"),
        }
        failed.push(name.to_owned());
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

/// Returns a future that resolves on Ctrl-C, the only shutdown signal
/// outside Unix.
#[cfg(not(unix))]
pub fn shutdown_signal() -> io::Result<impl Future<Output = ()> + Send + 'static> {
    Ok(async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "cannot listen for Ctrl-C, serving until killed");
            std::future::pending::<()>().await;
        }
    })
}
