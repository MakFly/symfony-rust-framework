//! HTTP serving with graceful shutdown, /health and /ready (US-11.3, DEV-SFR-65);
//! debug mode (US-1.0, DEV-SFR-78).
//!
//! [`with_error_handling`] is the server's debug switch, set from
//! `APP_DEBUG` by the `symfony` facade. As in Symfony, where `kernel.debug`
//! decides what the `ErrorListener` shows, debug mode changes what an error
//! response carries: on, a 500 problem holds the error detail, class and
//! trace; off, only its type, title and status (see `symfony-error`).
//! Panics and unhandled errors become problems in both modes.

use std::{error::Error, future::Future, io, pin::Pin, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{Request, State},
    http::{Method, StatusCode},
    middleware::{self, Next},
    routing::get,
};
use serde_json::{Value, json};
use symfony_error::ProblemLayer;
use tokio::{net::TcpListener, task::JoinSet};
use tower::ServiceExt;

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
/// with the failing check names otherwise) are answered by a middleware on
/// `app`, so every other request reaches `app` as if the probes were not
/// there. An `app` route for `GET /health` or `GET /ready` is shadowed by the
/// probe. Checks run concurrently, one that has not answered within
/// `timeout` fails, and they are cancelled with the `/ready` request.
pub fn with_probes(app: Router, checks: Vec<Arc<dyn ReadinessCheck>>, timeout: Duration) -> Router {
    let probes = Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .with_state(Checks {
            checks: checks.into(),
            timeout,
        });
    app.layer(middleware::from_fn(move |request: Request, next: Next| {
        let probes = probes.clone();
        async move {
            let probe = matches!(*request.method(), Method::GET | Method::HEAD)
                && matches!(request.uri().path(), "/health" | "/ready");
            if probe {
                probes
                    .oneshot(request)
                    .await
                    .unwrap_or_else(|never| match never {})
            } else {
                next.run(request).await
            }
        }
    }))
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn ready(State(checks): State<Checks>) -> (StatusCode, Json<Value>) {
    // Dropping the set when the request is cancelled aborts the checks.
    let mut running = JoinSet::new();
    for (index, check) in checks.checks.iter().enumerate() {
        let (check, timeout) = (check.clone(), checks.timeout);
        running.spawn(async move { (index, tokio::time::timeout(timeout, check.check()).await) });
    }
    // A check that panicked never reports and stays `None`: it failed.
    let mut outcomes: Vec<Option<&str>> = vec![None; checks.checks.len()];
    while let Some(joined) = running.join_next().await {
        let Ok((index, outcome)) = joined else {
            continue;
        };
        // The error text can carry connection strings: it is never logged.
        outcomes[index] = Some(match outcome {
            Ok(Ok(())) => "passed",
            Ok(Err(_)) => "failed",
            Err(_) => "timed out",
        });
    }
    let mut failed = Vec::new();
    for (check, outcome) in checks.checks.iter().zip(outcomes) {
        let outcome = outcome.unwrap_or("panicked");
        if outcome != "passed" {
            tracing::warn!(check = check.name(), outcome, "readiness check failed");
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

/// Renders the errors and panics of `app` as problem responses, with their
/// detail, class and trace when `debug` is on (Symfony's `kernel.debug`).
pub fn with_error_handling(app: Router, debug: bool) -> Router {
    app.layer(ProblemLayer::new(debug))
}

/// Serves `app` until `shutdown` resolves. The listener is then closed, so
/// new connections are refused, and the call returns once every request in
/// flight has completed. Each request carries its client's address
/// (`ConnectInfo<SocketAddr>`), Symfony's `REMOTE_ADDR`.
pub async fn serve<F>(listener: TcpListener, app: Router, shutdown: F) -> io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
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

/// Registers the Ctrl-C handler now, the only shutdown signal on Windows,
/// and returns a future that resolves on it.
#[cfg(windows)]
pub fn shutdown_signal() -> io::Result<impl Future<Output = ()> + Send + 'static> {
    let mut ctrl_c = tokio::signal::windows::ctrl_c()?;
    Ok(async move {
        ctrl_c.recv().await;
    })
}
