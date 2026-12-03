//! The kernel's stopwatch timing (US-11.5, DEV-SFR-79, criterion 3).

use std::any::type_name;
use std::sync::{Arc, Mutex};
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
use symfony_stopwatch::{Stopwatch, StopwatchEvent};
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

/// Keeps the events of the request's section, read last at
/// `kernel.terminate`, as a profiler would.
struct Collect(Arc<Stopwatch>, Arc<Mutex<Vec<StopwatchEvent>>>);

impl Listener for Collect {
    type Event = KernelTerminate;
    const PRIORITY: i32 = -100;

    fn handle<'a>(&'a self, event: &'a mut KernelTerminate) -> BoxFuture<'a> {
        Box::pin(async move {
            let token = event.request().extensions.get::<StopwatchToken>().unwrap();
            *self.1.lock().unwrap() = self.0.section_events(token.as_str());
        })
    }
}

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
    let collected = Arc::new(Mutex::new(Vec::new()));
    let dispatcher = EventDispatcher::new()
        .listen(OnRequest::new(&clock))
        .listen(OnController::new(&clock))
        .listen(OnResponse::new(&clock))
        .listen(OnTerminate::new(&clock))
        .listen(Collect(stopwatch.clone(), collected.clone()));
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

    // Once the request is over, its section has left the stopwatch.
    assert!(stopwatch.section_events(&token).is_empty());
    assert!(stopwatch.sections().is_empty());
    let collected = collected.lock().unwrap().clone();
    let events: Vec<_> = collected
        .iter()
        .filter(|event| event.name() != type_name::<Collect>())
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
    let section = &collected[0];
    assert_eq!(section.periods().len(), 2);
    assert!(!section.is_started());
}

#[tokio::test]
async fn kernel_without_stopwatch_times_nothing() {
    let router = Router::new().route("/", get(async |found| token(found)));
    let kernel = Kernel::new(router, EventDispatcher::new());

    assert_eq!(send(kernel, "/").await, "none");
}

/// Which of these events the running request's current section has.
fn seen(stopwatch: &Stopwatch) -> String {
    let names = ["kernel.request", "controller", "first-work", "second-work"];
    let seen: Vec<_> = names
        .into_iter()
        .filter(|name| stopwatch.get_event(name).is_ok())
        .collect();
    seen.join(",")
}

#[tokio::test]
async fn concurrent_requests_keep_their_sections_apart() {
    let stopwatch = Arc::new(Stopwatch::new(mock_clock()));
    let second_ran = Arc::new(Notify::new());
    let router = {
        let (first, second) = (stopwatch.clone(), stopwatch.clone());
        let (waiting, notifying) = (second_ran.clone(), second_ran.clone());
        Router::new()
            .route(
                "/first",
                get(move || async move {
                    first.start("first-work", None);
                    // The second request runs its handler meanwhile.
                    waiting.notified().await;
                    first.stop("first-work").unwrap();
                    seen(&first)
                }),
            )
            .route(
                "/second",
                get(move || async move {
                    second.start("second-work", None);
                    second.stop("second-work").unwrap();
                    notifying.notify_one();
                    seen(&second)
                }),
            )
    };
    let kernel = Kernel::new(router, EventDispatcher::new()).with_stopwatch(stopwatch.clone());

    let (first, second) = tokio::join!(send(kernel.clone(), "/first"), send(kernel, "/second"));

    assert_eq!(first, "kernel.request,controller,first-work");
    assert_eq!(second, "kernel.request,controller,second-work");
}

#[tokio::test]
async fn debug_requests_leave_no_section_behind() {
    let stopwatch = Arc::new(Stopwatch::new(mock_clock()));
    let terminate = EventDispatcher::new().listen(OnTerminate::new(&mock_clock()));
    let router = Router::new().route("/", get(async || "ok"));
    // With and without a `kernel.terminate` listener: the scope is closed
    // after it, or with the response.
    for dispatcher in [EventDispatcher::new(), terminate] {
        let kernel = Kernel::new(router.clone(), dispatcher).with_stopwatch(stopwatch.clone());
        let terminations = kernel.terminations();
        for _ in 0..3 {
            assert_eq!(send(kernel.clone(), "/").await, "ok");
        }
        terminations.wait().await;
        assert!(stopwatch.sections().is_empty());
        assert!(stopwatch.get_event("__section__.child").is_err());
    }
}
