use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use app::{Container, Timed, routes};
use symfony::Kernel;
use symfony::axum::Router;
use symfony::axum::http::Method;
use symfony::clock::{Clock, MockClock, Modify, NativeClock};
use symfony::config::Environment;
use symfony::container::Overrides;
use symfony::stopwatch::Stopwatch;
use symfony::test::Client;
use tracing_subscriber::layer::SubscriberExt;

/// 2023-11-14T22:13:20Z.
const FROZEN: u64 = 1_700_000_000;

fn kernel(debug: &str, overrides: &Overrides) -> Kernel<Container> {
    let real = HashMap::from([("APP_DEBUG".to_owned(), debug.to_owned())]);
    let env =
        Environment::load_from(real, env!("CARGO_MANIFEST_DIR")).expect("the environment loads");
    Kernel::boot_with(env, routes(), overrides).expect("the kernel boots")
}

fn mock_clock() -> Overrides {
    let mock = MockClock::new(UNIX_EPOCH + Duration::from_secs(FROZEN));
    Overrides::new().set::<dyn Clock>(Arc::new(mock))
}

#[test]
fn dyn_clock_is_the_native_clock_by_default() {
    let kernel = kernel("1", &Overrides::new());
    let native = Container::definitions()
        .into_iter()
        .find(|definition| definition.id == "NativeClock")
        .expect("NativeClock is a service");
    assert_eq!(native.aliases, ["dyn Clock"]);
    // The injected clock follows the system clock, unlike a mock: read
    // between two readings of the system clock, it falls between them.
    let before = NativeClock.now();
    let injected = kernel.container().get::<dyn Clock>().now();
    let after = NativeClock.now();
    assert!(
        before <= injected && injected <= after,
        "{before:?} <= {injected:?} <= {after:?}"
    );
}

fn plain_app() -> Router {
    kernel("1", &Overrides::new()).router()
}

#[symfony::test(app = plain_app)]
async fn fully_qualified_route_prefix_applies_to_its_routes(client: Client) {
    let response = client.request(Method::GET, "/api/ping").await;
    response.assert_response_is_successful();
    assert_eq!(response.text(), "pong");
    client
        .request(Method::GET, "/ping")
        .await
        .assert_response_status_code_same(404);
}

fn mocked_app() -> Router {
    kernel("1", &mock_clock()).router()
}

#[symfony::test(app = mocked_app)]
async fn test_client_replaces_the_clock_with_a_mock_clock(client: Client) {
    let response = client.request(Method::GET, "/now").await;
    response.assert_response_is_successful();
    assert_eq!(response.text(), FROZEN.to_string());
}

/// Log lines written by the layer under test.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn log_layer_timestamps_through_the_container_clock() {
    let kernel = kernel("1", &mock_clock());
    let lines = Lines::default();
    let writer = lines.clone();
    let layer = kernel
        .log_layer(move || writer.clone())
        .expect("LOG_LEVEL is unset");
    let subscriber = tracing_subscriber::registry().with(layer);
    tracing::subscriber::with_default(subscriber, || tracing::info!("booted"));
    let written = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    assert!(
        written.starts_with("2023-11-14T22:13:20.000000Z  INFO "),
        "{written}"
    );
}

fn debug_app() -> Router {
    kernel("1", &Overrides::new()).router()
}

fn no_debug_app() -> Router {
    kernel("0", &Overrides::new()).router()
}

#[symfony::test(app = debug_app)]
async fn app_debug_on_shows_the_error_detail(client: Client) {
    client
        .request(Method::GET, "/fail")
        .await
        .assert_response_status_code_same(500)
        .assert_json_path("/detail", "the database rejected the password");
}

#[symfony::test(app = no_debug_app)]
async fn app_debug_off_hides_the_error_detail(client: Client) {
    let response = client.request(Method::GET, "/fail").await;
    response.assert_response_status_code_same(500);
    let body = response.text();
    assert!(
        !body.contains("detail") && !body.contains("password"),
        "{body}"
    );
}

#[test]
fn stopwatch_is_autowired_and_reads_the_container_clock() {
    let mock = Arc::new(MockClock::new(UNIX_EPOCH + Duration::from_secs(FROZEN)));
    let clock: Arc<dyn Clock> = mock.clone();
    let kernel = kernel("0", &Overrides::new().set::<dyn Clock>(clock));
    let stopwatch = kernel.container().get::<Stopwatch>();
    let timed = kernel.container().get::<Timed>();
    assert!(Arc::ptr_eq(timed.stopwatch(), &stopwatch), "one shared stopwatch");

    stopwatch.start("query", "app");
    mock.modify(Modify::Add(Duration::from_millis(42)));
    let event = stopwatch.stop("query").unwrap();
    assert_eq!(event.duration(), Duration::from_millis(42));
}

/// The container's stopwatch of the app the running test drives.
fn timed_app(debug: &str, stopwatch: &OnceLock<Arc<Stopwatch>>) -> Router {
    let kernel = kernel(debug, &mock_clock());
    assert!(stopwatch.set(kernel.container().get::<Stopwatch>()).is_ok());
    kernel.router()
}

static DEBUG_STOPWATCH: OnceLock<Arc<Stopwatch>> = OnceLock::new();

fn debug_timed_app() -> Router {
    timed_app("1", &DEBUG_STOPWATCH)
}

#[symfony::test(app = debug_timed_app)]
async fn debug_request_is_timed_in_a_section(client: Client) {
    let response = client.request(Method::GET, "/timed").await;
    response.assert_response_is_successful();
    let token = response.text();

    let stopwatch = DEBUG_STOPWATCH.get().unwrap();
    let events: Vec<_> = stopwatch
        .section_events(&token)
        .iter()
        .map(|event| (event.name().to_owned(), event.duration()))
        .collect();
    let seven = Duration::from_millis(7);
    let expected = [
        ("__section__", seven),
        ("kernel.request", Duration::ZERO),
        ("kernel.controller", Duration::ZERO),
        ("controller", seven),
        ("work", seven),
        ("kernel.response", Duration::ZERO),
    ]
    .map(|(name, duration)| (name.to_owned(), duration));
    assert_eq!(events, expected);
}

static NO_DEBUG_STOPWATCH: OnceLock<Arc<Stopwatch>> = OnceLock::new();

fn no_debug_timed_app() -> Router {
    timed_app("0", &NO_DEBUG_STOPWATCH)
}

#[symfony::test(app = no_debug_timed_app)]
async fn request_outside_debug_is_not_timed(client: Client) {
    let response = client.request(Method::GET, "/timed").await;
    response.assert_response_is_successful();
    assert_eq!(response.text(), "none");

    // The handler's own event, and nothing from the kernel: no section.
    let stopwatch = NO_DEBUG_STOPWATCH.get().unwrap();
    assert!(stopwatch.get_event("work").is_ok());
    for kernel_event in ["__section__.child", "kernel.request", "controller"] {
        assert!(stopwatch.get_event(kernel_event).is_err(), "{kernel_event}");
    }
}
