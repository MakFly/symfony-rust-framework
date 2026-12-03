//! Review finding 5 (DEV-SFR-10): a panic caught by `ProblemLayer` never
//! reaches the previous panic hook (stderr by default); other panics still do.
//! Alone in its binary because it replaces the process-wide hook.

use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use symfony_error::ProblemLayer;
use tower::ServiceExt;

async fn panicking() -> &'static str {
    panic!("secret=hunter2")
}

static PREVIOUS_HOOK_CALLS: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn caught_panics_skip_the_previous_hook_and_others_reach_it() {
    std::panic::set_hook(Box::new(|_| {
        PREVIOUS_HOOK_CALLS.fetch_add(1, Ordering::SeqCst);
    }));
    let router = Router::new()
        .route("/", get(panicking))
        .layer(ProblemLayer::new(false));

    let response = router.oneshot(Request::new(Body::empty())).await.unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(PREVIOUS_HOOK_CALLS.load(Ordering::SeqCst), 0);

    assert!(std::panic::catch_unwind(|| panic!("outside the layer")).is_err());
    assert_eq!(PREVIOUS_HOOK_CALLS.load(Ordering::SeqCst), 1);
}
