use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::MatchedPath,
    http::{Method, Request, StatusCode, header::ALLOW},
    routing::get as route_get,
};
use serde_json::{Value, json};
use symfony_server::{CheckFuture, ReadinessCheck, with_probes};
use tokio::sync::{Barrier, Notify};
use tower::ServiceExt;

const TIMEOUT: Duration = Duration::from_secs(3);

struct FakeCheck {
    name: &'static str,
    reachable: bool,
}

/// Never answers, like a database that accepted the connection and hangs.
struct HangingCheck(&'static str);

impl ReadinessCheck for HangingCheck {
    fn name(&self) -> &str {
        self.0
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin(std::future::pending())
    }
}

impl ReadinessCheck for FakeCheck {
    fn name(&self) -> &str {
        self.name
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async move {
            if self.reachable {
                Ok(())
            } else {
                Err(format!("postgres://app:s3cr3t@db/{} is unreachable", self.name).into())
            }
        })
    }
}

fn check(name: &'static str, reachable: bool) -> Arc<dyn ReadinessCheck> {
    Arc::new(FakeCheck { name, reachable })
}

async fn get(checks: Vec<Arc<dyn ReadinessCheck>>, path: &str) -> (StatusCode, Value) {
    get_within(checks, path, TIMEOUT).await
}

async fn get_within(
    checks: Vec<Arc<dyn ReadinessCheck>>,
    path: &str,
    timeout: Duration,
) -> (StatusCode, Value) {
    let (status, body) = send(Router::new(), checks, timeout, Method::GET, path).await;
    (status, serde_json::from_str(&body).unwrap())
}

async fn send(
    app: Router,
    checks: Vec<Arc<dyn ReadinessCheck>>,
    timeout: Duration,
    method: Method,
    path: &str,
) -> (StatusCode, String) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::empty())
        .unwrap();
    let response = with_probes(app, checks, timeout)
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn health_is_alive_while_ready_reports_the_failing_checks() {
    let checks = || vec![check("database", false), check("cache", true)];

    assert_eq!(
        get(checks(), "/health").await,
        (StatusCode::OK, json!({ "status": "ok" }))
    );
    assert_eq!(
        get(checks(), "/ready").await,
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "status": "unavailable", "failed": ["database"] })
        )
    );
    assert_eq!(
        get(vec![check("database", true)], "/ready").await,
        (StatusCode::OK, json!({ "status": "ready" }))
    );
}

#[tokio::test]
async fn ready_fails_a_check_that_does_not_answer_in_time() {
    let checks = vec![
        check("database", true),
        Arc::new(HangingCheck("broker")) as _,
    ];

    assert_eq!(
        get_within(checks, "/ready", Duration::from_millis(50)).await,
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "status": "unavailable", "failed": ["broker"] })
        )
    );
}

#[tokio::test]
async fn ready_runs_checks_concurrently_within_one_timeout() {
    let timeout = Duration::from_millis(200);
    let checks = vec![
        Arc::new(HangingCheck("broker")) as _,
        Arc::new(HangingCheck("cache")) as _,
    ];

    let started = Instant::now();
    let response = get_within(checks, "/ready", timeout).await;
    let elapsed = started.elapsed();

    assert_eq!(
        response,
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "status": "unavailable", "failed": ["broker", "cache"] })
        )
    );
    assert!(elapsed < timeout * 3 / 2, "{elapsed:?}");
}

#[tokio::test]
async fn probes_shadow_their_paths_and_forward_every_other_request_to_the_app() {
    let app = Router::new()
        .route("/", route_get(|| async { "home" }))
        .route(
            "/health",
            route_get(|| async { "app health" })
                .post(|path: MatchedPath| async move { path.as_str().to_owned() }),
        );
    let send = async |method: Method, path: &str| {
        send(app.clone(), Vec::new(), TIMEOUT, method, path).await
    };

    assert_eq!(
        send(Method::GET, "/health").await,
        (StatusCode::OK, r#"{"status":"ok"}"#.to_owned())
    );
    assert_eq!(send(Method::HEAD, "/ready").await.0, StatusCode::OK);
    // The app sees its own route, untouched by the probes.
    assert_eq!(
        send(Method::POST, "/health").await,
        (StatusCode::OK, "/health".to_owned())
    );
    let request = Request::post("/health").body(Body::empty()).unwrap();
    let response = with_probes(app.clone(), Vec::new(), TIMEOUT)
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.headers().get(ALLOW), None);
    assert_eq!(
        send(Method::GET, "/").await,
        (StatusCode::OK, "home".to_owned())
    );
    assert_eq!(send(Method::GET, "/missing").await.0, StatusCode::NOT_FOUND);
}

/// Passes only once `parties` checks wait on the barrier together, so it
/// can pass only when the checks run at the same time.
struct TogetherCheck {
    name: &'static str,
    barrier: Arc<Barrier>,
}

impl ReadinessCheck for TogetherCheck {
    fn name(&self) -> &str {
        self.name
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async move {
            self.barrier.wait().await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn ready_runs_its_checks_at_the_same_time() {
    let barrier = Arc::new(Barrier::new(2));
    let checks = ["database", "cache"]
        .map(|name| {
            Arc::new(TogetherCheck {
                name,
                barrier: barrier.clone(),
            }) as _
        })
        .to_vec();

    assert_eq!(
        get_within(checks, "/ready", Duration::from_secs(1)).await,
        (StatusCode::OK, json!({ "status": "ready" }))
    );
}

/// Signals when its check starts and when that check is dropped.
struct ObservedCheck {
    started: Arc<Notify>,
    dropped: Arc<Notify>,
}

struct NotifyOnDrop(Arc<Notify>);

impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

impl ReadinessCheck for ObservedCheck {
    fn name(&self) -> &str {
        "database"
    }

    fn check(&self) -> CheckFuture<'_> {
        let guard = NotifyOnDrop(self.dropped.clone());
        Box::pin(async move {
            let _guard = guard;
            self.started.notify_one();
            std::future::pending().await
        })
    }
}

#[tokio::test]
async fn cancelling_ready_cancels_its_checks() {
    let (started, dropped) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let check = ObservedCheck {
        started: started.clone(),
        dropped: dropped.clone(),
    };
    let request = tokio::spawn(get_within(
        vec![Arc::new(check)],
        "/ready",
        Duration::from_secs(60),
    ));
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("the check never started");

    request.abort();

    tokio::time::timeout(Duration::from_secs(5), dropped.notified())
        .await
        .expect("the check kept running after /ready was cancelled");
}
