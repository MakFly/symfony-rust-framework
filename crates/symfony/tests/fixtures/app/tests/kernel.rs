use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use app::{Container, Mailer, routes};
use symfony::Kernel;
use symfony::axum::Router;
use symfony::axum::http::Method;
use symfony::clock::{Clock, MockClock, NativeClock};
use symfony::config::Environment;
use symfony::container::Overrides;
use symfony::log::{Formatter, Handler, Monolog, Stream};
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
    let (layer, _guard) = kernel
        .log_layer(Monolog::new().handler(Handler::stream(Stream::writer(writer))))
        .expect("LOG_LEVEL is unset");
    let subscriber = tracing_subscriber::registry().with(layer);
    tracing::subscriber::with_default(subscriber, || tracing::info!("booted"));
    let written = lines.text();
    assert!(
        written.starts_with("2023-11-14T22:13:20.000000Z app.INFO "),
        "{written}"
    );
}

impl Lines {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[test]
fn channel_logger_is_injected_and_tags_its_lines() {
    let kernel = kernel("1", &Overrides::new());
    let lines = Lines::default();
    let handler = Handler::stream(Stream::writer(lines.clone())).formatter(Formatter::Json);
    let (layer, _guard) = kernel
        .log_layer(Monolog::new().handler(handler))
        .expect("LOG_LEVEL is unset");
    let subscriber = tracing_subscriber::registry().with(layer);
    tracing::subscriber::with_default(subscriber, || kernel.container().get::<Mailer>().send());
    let written = lines.text();
    assert!(
        written.contains(r#""channel":"mailer""#) && written.contains("mail sent"),
        "{written}"
    );
}

#[symfony::test(app = plain_app)]
async fn each_request_has_its_own_fingers_crossed_buffer(client: Client) {
    let kernel = kernel("1", &Overrides::new());
    let lines = Lines::default();
    let (layer, _guard) = kernel
        .log_layer(Monolog::prod(Stream::writer(lines.clone())))
        .expect("LOG_LEVEL is unset");
    // The test runs on one thread: the subscriber sees both requests.
    let _default = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
    client
        .request(Method::GET, "/now")
        .await
        .assert_response_is_successful();
    client
        .request(Method::GET, "/fail")
        .await
        .assert_response_status_code_same(500);
    let written = lines.text();
    assert!(written.contains("connecting to the database"), "{written}");
    assert!(written.contains("unhandled error"), "{written}");
    assert!(!written.contains("telling the time"), "{written}");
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
