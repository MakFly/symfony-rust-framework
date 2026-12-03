use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use symfony_server::{CheckFuture, ReadinessCheck, probes};
use tower::ServiceExt;

struct FakeCheck {
    name: &'static str,
    reachable: bool,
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
                Err(format!("{} is unreachable", self.name).into())
            }
        })
    }
}

fn check(name: &'static str, reachable: bool) -> Arc<dyn ReadinessCheck> {
    Arc::new(FakeCheck { name, reachable })
}

async fn get(checks: Vec<Arc<dyn ReadinessCheck>>, path: &str) -> (StatusCode, Value) {
    let request = Request::get(path).body(Body::empty()).unwrap();
    let response = probes(checks).oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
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
