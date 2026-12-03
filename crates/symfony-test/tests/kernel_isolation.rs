//! US-10.1 (DEV-SFR-57): "Chaque test démarre son propre kernel isolé",
//! proven with the real `symfony_http_kernel::Kernel`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::{HeaderValue, Method};
use axum::routing::get;
use symfony_http_kernel::{BoxFuture, EventDispatcher, Kernel, KernelResponse, Listener};
use symfony_test::Client;

/// Counts the requests its kernel handled and reports the count in an
/// `x-kernel-requests` response header.
struct RequestCounter(Arc<AtomicUsize>);

impl Listener for RequestCounter {
    type Event = KernelResponse;

    fn handle<'a>(&'a self, event: &'a mut KernelResponse) -> BoxFuture<'a> {
        Box::pin(async move {
            let count = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            event
                .response_mut()
                .headers_mut()
                .insert("x-kernel-requests", HeaderValue::from(count));
        })
    }
}

/// Boots a kernel with its own dispatcher and its own listener state.
fn kernel() -> Kernel<Router> {
    let router = Router::new().route("/", get(|| async { "home" }));
    let dispatcher = EventDispatcher::new().listen(RequestCounter(Arc::new(AtomicUsize::new(0))));
    Kernel::new(router, dispatcher)
}

// Both tests send two requests through the kernel and expect its counter to
// read 1 then 2. With a kernel shared between tests, whichever runs second (or
// interleaves) would read higher counts.

#[symfony_test::test(app = kernel)]
async fn each_test_boots_its_own_kernel_first(client: Client) {
    two_requests_count_from_one(&client).await;
}

#[symfony_test::test(app = kernel)]
async fn each_test_boots_its_own_kernel_second(client: Client) {
    two_requests_count_from_one(&client).await;
}

async fn two_requests_count_from_one(client: &Client) {
    for expected in ["1", "2"] {
        let response = client.request(Method::GET, "/").await;
        response.assert_response_is_successful();
        assert_eq!(response.headers()["x-kernel-requests"], expected);
    }
}
