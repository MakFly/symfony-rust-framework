//! The kernel's stopwatch timing (US-11.5, DEV-SFR-79, criterion 3).

use std::any::type_name;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Request};
use axum::routing::get;
use symfony_clock::{MockClock, Modify};
use symfony_http_kernel::{
    BoxFuture, Event, EventDispatcher, Kernel, KernelController, KernelRequest, KernelResponse,
    KernelTerminate, Listener, StopwatchToken,
};
use symfony_stopwatch::Stopwatch;
use tokio::sync::Notify;
use tower::ServiceExt as _;

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

fn mock_clock() -> Arc<MockClock> {
    Arc::new(MockClock::new(SystemTime::UNIX_EPOCH + ms(1_000_000)))
}

/// A listener of `E` that moves the clock forward by `MILLIS`.
struct Advance<E, const MILLIS: u64>(Arc<MockClock>, std::marker::PhantomData<fn(E)>);

impl<E, const MILLIS: u64> Advance<E, MILLIS> {
    fn new(clock: &Arc<MockClock>) -> Self {
        Self(Arc::clone(clock), std::marker::PhantomData)
    }
}

impl<E: Event, const MILLIS: u64> Listener for Advance<E, MILLIS> {
    type Event = E;

    fn handle<'a>(&'a self, _: &'a mut E) -> BoxFuture<'a> {
        Box::pin(async move { self.0.modify(Modify::Add(ms(MILLIS))) })
    }
}

type OnRequest = Advance<KernelRequest, 3>;
type OnController = Advance<KernelController, 5>;
type OnResponse = Advance<KernelResponse, 11>;
type OnTerminate = Advance<KernelTerminate, 13>;

/// The section token the handler saw, "none" without one.
fn token(token: Option<Extension<StopwatchToken>>) -> String {
    token.map_or_else(
        || "none".to_owned(),
        |Extension(token)| token.as_str().to_owned(),
    )
}

async fn send(kernel: Kernel<Router>, uri: &str) -> String {
    let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
    let response = kernel.oneshot(request).await.unwrap();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

#[tokio::test]
async fn debug_kernel_times_a_section_per_request_with_its_listeners_and_handler() {
    let clock = mock_clock();
    let stopwatch = Arc::new(Stopwatch::new(clock.clone()));
    let dispatcher = EventDispatcher::new()
        .listen(OnRequest::new(&clock))
        .listen(OnController::new(&clock))
        .listen(OnResponse::new(&clock))
        .listen(OnTerminate::new(&clock));
    let handler_clock = clock.clone();
    let router = Router::new().route(
        "/",
        get(move |found: Option<Extension<StopwatchToken>>| async move {
            handler_clock.modify(Modify::Add(ms(7)));
            token(found)
        }),
    );
    let kernel = Kernel::new(router, dispatcher).with_stopwatch(stopwatch.clone());
    let terminations = kernel.terminations();

    let token = send(kernel, "/").await;
    terminations.wait().await;

    let events: Vec<_> = stopwatch
        .section_events(&token)
        .into_iter()
        .map(|event| {
            let name = event.name().to_owned();
            (name, event.category().to_owned(), event.duration())
        })
        .collect();
    let expected = [
        ("__section__", "default", ms(3 + 5 + 7 + 11 + 13)),
        ("kernel.request", "section", ms(3)),
        (type_name::<OnRequest>(), "event_listener", ms(3)),
        ("kernel.controller", "section", ms(5)),
        (type_name::<OnController>(), "event_listener", ms(5)),
        ("controller", "section", ms(7)),
        ("kernel.response", "section", ms(11)),
        (type_name::<OnResponse>(), "event_listener", ms(11)),
        ("kernel.terminate", "section", ms(13)),
        (type_name::<OnTerminate>(), "event_listener", ms(13)),
    ]
    .map(|(name, category, duration)| (name.to_owned(), category.to_owned(), duration));
    assert_eq!(events, expected);
    // `kernel.terminate` reopened the section after it was stopped.
    let section = &stopwatch.section_events(&token)[0];
    assert_eq!(section.periods().len(), 2);
    assert!(!section.is_started());
}

#[tokio::test]
async fn kernel_without_stopwatch_times_nothing() {
    let router = Router::new().route("/", get(async |found| token(found)));
    let kernel = Kernel::new(router, EventDispatcher::new());

    assert_eq!(send(kernel, "/").await, "none");
}

#[tokio::test]
async fn concurrent_requests_keep_their_sections_apart() {
    let stopwatch = Arc::new(Stopwatch::new(mock_clock()));
    let second_started = Arc::new(Notify::new());
    let router = {
        let (first, second) = (stopwatch.clone(), stopwatch.clone());
        let (waiting, notifying) = (second_started.clone(), second_started.clone());
        Router::new()
            .route(
                "/first",
                get(move |found: Option<Extension<StopwatchToken>>| async move {
                    first.start("first-work", None);
                    waiting.notified().await;
                    let _ = first.stop("first-work");
                    token(found)
                }),
            )
            .route(
                "/second",
                get(move |found: Option<Extension<StopwatchToken>>| async move {
                    second.start("second-work", None);
                    notifying.notify_one();
                    let _ = second.stop("second-work");
                    token(found)
                }),
            )
    };
    let kernel = Kernel::new(router, EventDispatcher::new()).with_stopwatch(stopwatch.clone());

    let (first, second) = tokio::join!(send(kernel.clone(), "/first"), send(kernel, "/second"));

    let names = |token: &str| -> Vec<String> {
        stopwatch
            .section_events(token)
            .iter()
            .map(|event| event.name().to_owned())
            .collect()
    };
    let expected = |work: &str| {
        [
            "__section__",
            "kernel.request",
            "kernel.controller",
            "controller",
            work,
            "kernel.response",
        ]
        .map(str::to_owned)
    };
    assert_ne!(first, second);
    assert_eq!(names(&first), expected("first-work"));
    assert_eq!(names(&second), expected("second-work"));
}
