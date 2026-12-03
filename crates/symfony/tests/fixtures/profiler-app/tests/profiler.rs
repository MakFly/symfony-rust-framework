use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use profiler_app::{Container, CountingCollector, CountingData, routes};
use symfony::Kernel;
use symfony::axum::Router;
use symfony::axum::http::Method;
use symfony::clock::{Clock, MockClock};
use symfony::config::Environment;
use symfony::container::Overrides;
use symfony::log::Monolog;
use symfony::profiler::{ExceptionData, LogsData, Profiler, RequestData, RouterData, TimeData};
use symfony::test::Client;
use tracing_subscriber::layer::SubscriberExt;

/// 2023-11-14T22:13:20Z.
const FROZEN: u64 = 1_700_000_000;

/// A fresh cache directory for one test.
fn cache_dir(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("profiler")
        .join(test);
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn kernel(vars: &[(&str, &str)]) -> Kernel<Container> {
    let real = vars
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect::<HashMap<_, _>>();
    let env =
        Environment::load_from(real, env!("CARGO_MANIFEST_DIR")).expect("the environment loads");
    let clock: Arc<dyn Clock> = Arc::new(MockClock::new(UNIX_EPOCH + Duration::from_secs(FROZEN)));
    let overrides = Overrides::new().set::<dyn Clock>(clock);
    Kernel::boot_with(env, routes(), &overrides).expect("the kernel boots")
}

/// The kernel the running test drives, kept for its assertions.
struct Booted {
    profiler: Option<Arc<Profiler>>,
    counting: Arc<CountingCollector>,
}

fn app(slot: &OnceLock<Booted>, vars: &[(&str, &str)]) -> Router {
    let kernel = kernel(vars);
    let booted = Booted {
        profiler: kernel.profiler().cloned(),
        counting: kernel.container().get::<CountingCollector>(),
    };
    assert!(slot.set(booted).is_ok());
    kernel.router()
}

/// Every file under `dir`, relative to it.
fn files(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let relative = path.strip_prefix(dir).unwrap();
                found.push(relative.display().to_string());
            }
        }
    }
    found.sort();
    found
}

static DEBUG: OnceLock<Booted> = OnceLock::new();

fn debug_app() -> Router {
    let dir = cache_dir("debug");
    app(
        &DEBUG,
        &[("APP_DEBUG", "1"), ("APP_CACHE_DIR", dir.to_str().unwrap())],
    )
}

/// Criterion 1: in debug mode the response carries X-Debug-Token, and the
/// profile is stored under `<cache dir>/<env>/profiler`, found by its token.
#[symfony::test(app = debug_app)]
async fn debug_response_carries_a_token_and_its_profile_is_stored(client: Client) {
    let response = client.request(Method::GET, "/timed/42").await;
    response.assert_response_is_successful();
    let token = response.headers()["x-debug-token"]
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(token.len(), 6);
    // Collected and written once the request is over.
    client
        .get_profile()
        .await
        .expect("the request was profiled");

    let profiler = DEBUG.get().unwrap().profiler.as_ref().unwrap();
    let profile = profiler
        .load_profile(&token)
        .await
        .unwrap()
        .expect("stored");
    assert_eq!(profile.token(), token);
    assert_eq!(profile.method(), "GET");
    assert_eq!(profile.url(), "/timed/42");
    assert_eq!(profile.status_code(), 200);
    assert_eq!(profile.time(), FROZEN);
    assert_eq!(profile.parent(), None);
    let found = profiler.find(10).await.unwrap();
    assert_eq!(found, [profile.summary()]);

    let stored = files(&cache_dir_of("debug").join("dev/profiler"));
    let file = format!("{}/{}/{token}", &token[4..], &token[2..4]);
    assert_eq!(stored, [file, "index.jsonl".to_owned()]);
}

/// The directory `cache_dir` gave, without clearing it.
fn cache_dir_of(test: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("profiler")
        .join(test)
}

static NO_DEBUG: OnceLock<Booted> = OnceLock::new();

fn no_debug_app() -> Router {
    let dir = cache_dir("no-debug");
    app(
        &NO_DEBUG,
        &[("APP_DEBUG", "0"), ("APP_CACHE_DIR", dir.to_str().unwrap())],
    )
}

/// Criterion 1: outside debug mode, no header, no file, no collector runs.
#[symfony::test(app = no_debug_app)]
async fn outside_debug_nothing_is_profiled(client: Client) {
    client.enable_profiler();
    let response = client.request(Method::GET, "/timed/42").await;
    response.assert_response_is_successful();
    assert!(response.headers().get("x-debug-token").is_none());
    assert!(client.get_profile().await.is_none());

    let booted = NO_DEBUG.get().unwrap();
    assert!(booted.profiler.is_none());
    assert_eq!(booted.counting.calls(), 0);
    assert!(!cache_dir_of("no-debug").exists());
}

static COLLECTED: OnceLock<Booted> = OnceLock::new();

fn collected_app() -> Router {
    let dir = cache_dir("collected");
    app(
        &COLLECTED,
        &[("APP_DEBUG", "1"), ("APP_CACHE_DIR", dir.to_str().unwrap())],
    )
}

/// Criterion 2: the base collectors, and one the application added.
#[symfony::test(app = collected_app)]
async fn base_collectors_and_an_application_collector_fill_the_profile(client: Client) {
    let response = client.request(Method::GET, "/timed/42?page=2").await;
    response.assert_response_is_successful();
    let profile = client.get_profile().await.unwrap();

    let request = profile.collector::<RequestData>().unwrap();
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/timed/42");
    assert_eq!(request.query.as_deref(), Some("page=2"));
    assert_eq!(request.status_code, 200);
    assert_eq!(request.status_text, "OK");

    let router = profile.collector::<RouterData>().unwrap();
    assert_eq!(router.route.as_deref(), Some("timed"));
    assert_eq!(router.path.as_deref(), Some("/timed/{id}"));
    assert_eq!(router.params, [("id".to_owned(), "42".to_owned())]);
    assert!(!router.redirect);

    let time = profile.collector::<TimeData>().unwrap();
    assert_eq!(time.start_time, UNIX_EPOCH + Duration::from_secs(FROZEN));
    assert_eq!(
        time.event("work").unwrap().duration,
        Duration::from_millis(7)
    );
    assert_eq!(time.event("work").unwrap().category, "app");
    assert_eq!(
        time.event("controller").unwrap().duration,
        Duration::from_millis(7)
    );
    assert_eq!(time.duration, Duration::from_millis(7));

    assert_eq!(
        profile.collector::<ExceptionData>().unwrap().exception,
        None
    );
    assert_eq!(profile.collector::<CountingData>().unwrap().call, 1);

    client
        .request(Method::GET, "/fail")
        .await
        .assert_response_status_code_same(500);
    let profile = client.get_profile().await.unwrap();
    let exception = profile
        .collector::<ExceptionData>()
        .unwrap()
        .exception
        .unwrap();
    assert_eq!(exception.class, "profiler_app::Rejected");
    assert_eq!(exception.message, "the payment was rejected");
    assert_eq!(exception.status_code, 500);
    assert_eq!(profile.collector::<CountingData>().unwrap().call, 2);

    client
        .request(Method::GET, "/broken")
        .await
        .assert_response_status_code_same(500);
    let profile = client.get_profile().await.unwrap();
    let exception = profile
        .collector::<ExceptionData>()
        .unwrap()
        .exception
        .unwrap();
    assert_eq!(exception.class, "profiler_app::Rejected");
    assert_eq!(exception.message, "the payment was rejected");
    let router = profile.collector::<RouterData>().unwrap();
    assert_eq!(router.route.as_deref(), Some("broken"));
}

static TEST_ENV: OnceLock<Booted> = OnceLock::new();

fn test_env_app() -> Router {
    let dir = cache_dir("test-env");
    app(
        &TEST_ENV,
        &[
            ("APP_ENV", "test"),
            ("APP_CACHE_DIR", dir.to_str().unwrap()),
        ],
    )
}

/// Criterion 3: in the `test` environment, the client enables the profiler
/// for its next request and reads that request's profile, typed.
#[symfony::test(app = test_env_app)]
async fn test_client_enables_the_profiler_and_reads_typed_collectors(client: Client) {
    let response = client.request(Method::GET, "/timed/1").await;
    assert!(response.headers().get("x-debug-token").is_none());
    assert!(client.get_profile().await.is_none());

    client.enable_profiler();
    let response = client.request(Method::GET, "/timed/2").await;
    let token = response.headers()["x-debug-token"]
        .to_str()
        .unwrap()
        .to_owned();
    let profile = client.get_profile().await.expect("profiled");
    assert_eq!(profile.token(), token);
    let time: TimeData = profile.collector::<TimeData>().unwrap();
    assert_eq!(
        time.event("work").unwrap().duration,
        Duration::from_millis(7)
    );
    assert!(cache_dir_of("test-env").join("test/profiler").is_dir());

    // Only the next request.
    let response = client.request(Method::GET, "/timed/3").await;
    assert!(response.headers().get("x-debug-token").is_none());
}

thread_local! {
    /// The test thread's subscriber, installed by its app factory.
    static LOGGING: std::cell::RefCell<Option<Box<dyn std::any::Any>>> =
        const { std::cell::RefCell::new(None) };
}

static LOGGED: OnceLock<Booted> = OnceLock::new();

fn logged_app() -> Router {
    let dir = cache_dir("logged");
    let vars = [
        ("APP_DEBUG", "1"),
        ("APP_CACHE_DIR", dir.to_str().unwrap()),
        ("LOG_LEVEL", "error"),
    ];
    let kernel = kernel(&vars);
    // No handler: nothing is written, the profiler keeps the records.
    let (layer, guard) = kernel.log_layer(Monolog::new()).unwrap();
    let default = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
    LOGGING.set(Some(Box::new((default, guard))));
    let booted = Booted {
        profiler: kernel.profiler().cloned(),
        counting: kernel.container().get::<CountingCollector>(),
    };
    assert!(LOGGED.set(booted).is_ok());
    kernel.router()
}

/// Criterion 2: the request's logs, with their channel, whatever
/// `LOG_LEVEL` filters out of the handlers; nothing from outside the
/// request.
#[symfony::test(app = logged_app)]
async fn logger_collector_keeps_the_request_records(client: Client) {
    tracing::warn!("outside any request");
    client
        .request(Method::GET, "/logged")
        .await
        .assert_response_is_successful();
    let logs = client
        .get_profile()
        .await
        .unwrap()
        .collector::<LogsData>()
        .unwrap();

    let seen: Vec<_> = logs
        .logs
        .iter()
        .map(|record| {
            (
                record.level.as_str(),
                record.channel.as_str(),
                record.message.as_str(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            // The router's line, as Symfony's RouterListener logs it.
            ("INFO", "request", "Matched route \"logged\"."),
            ("INFO", "app", "order received"),
            ("WARN", "billing", "card about to expire"),
        ]
    );
    assert_eq!(logs.logs[1].context["order"], 7);
    assert_eq!(
        logs.logs[1].timestamp,
        UNIX_EPOCH + Duration::from_secs(FROZEN)
    );
    assert_eq!((logs.warning_count, logs.error_count), (1, 0));
}

fn console_app() -> Router {
    static CONSOLE: OnceLock<Booted> = OnceLock::new();
    let dir = std::env::var("PROFILER_CACHE_DIR").expect("facade.rs sets PROFILER_CACHE_DIR");
    app(&CONSOLE, &[("APP_DEBUG", "1"), ("APP_CACHE_DIR", &dir)])
}

/// Run by `symfony/tests/facade.rs`, which then reads the profiles with
/// `debug:profiler`.
#[symfony::test(app = console_app)]
async fn profiles_two_requests_for_the_console(client: Client) {
    for uri in ["/timed/1", "/fail"] {
        client.request(Method::GET, uri).await;
        let profile = client.get_profile().await.unwrap();
        println!("token {} {uri}", profile.token());
    }
}
