//! The web profiler's panels show the collected data (US-11.8,
//! DEV-SFR-82). Alone in its binary: `tracing` caches whether a log line
//! has a subscriber, and a test running in parallel without one could
//! leave the lines of this test unrecorded.

use std::collections::HashMap;
use std::path::Path;

use profiler_app::routes;
use symfony::Kernel;
use symfony::axum::Router;
use symfony::axum::http::Method;
use symfony::config::Environment;
use symfony::container::Overrides;
use symfony::log::Monolog;
use symfony::test::Client;
use tracing_subscriber::layer::SubscriberExt;

thread_local! {
    /// The test thread's log subscriber, installed by `data_app`.
    static LOGGING: std::cell::RefCell<Option<Box<dyn std::any::Any>>> =
        const { std::cell::RefCell::new(None) };
}

fn data_app() -> Router {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("web-profiler")
        .join("data");
    let _ = std::fs::remove_dir_all(&dir);
    let vars: HashMap<String, String> = [
        ("APP_DEBUG".to_owned(), "1".to_owned()),
        ("APP_CACHE_DIR".to_owned(), dir.display().to_string()),
    ]
    .into();
    let env =
        Environment::load_from(vars, env!("CARGO_MANIFEST_DIR")).expect("the environment loads");
    let kernel: Kernel<profiler_app::Container> =
        Kernel::boot_with(env, routes(), &Overrides::new()).expect("the kernel boots");
    // No handler: nothing is written, the profiler keeps the records.
    let (layer, guard) = kernel.log_layer(Monolog::new()).unwrap();
    let default = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
    LOGGING.set(Some(Box::new((default, guard))));
    kernel.router()
}

/// Requests `uri` and returns the token of its stored profile.
async fn profiled(client: &Client, uri: &str) -> String {
    let response = client.request(Method::GET, uri).await;
    let token = response.headers()["x-debug-token"]
        .to_str()
        .unwrap()
        .to_owned();
    client
        .get_profile()
        .await
        .expect("the request was profiled");
    token
}

/// Criterion 3: the collected data reaches its panel.
#[symfony::test(app = data_app)]
async fn collected_data_reaches_the_panels(client: Client) {
    let token = profiled(&client, "/logged").await;
    let logs = client
        .request(Method::GET, &format!("/_profiler/{token}?panel=logger"))
        .await
        .text();
    assert!(
        logs.contains("<span class=\"dump-inline\">card about to expire</span>"),
        "{logs}"
    );
    assert!(logs.contains("data-channel=\"billing\""));

    let token = profiled(&client, "/broken").await;
    let exception = client
        .request(Method::GET, &format!("/_profiler/{token}?panel=exception"))
        .await
        .text();
    assert!(
        exception.contains("<h2 class=\"exception-http\">"),
        "{exception}"
    );
    assert!(exception.contains("HTTP 500 <small>Internal Server Error</small>"));

    let router = client
        .request(Method::GET, &format!("/_profiler/{token}?panel=router"))
        .await
        .text();
    assert!(
        router.contains("<td class=\"break-long-words\">broken</td>"),
        "{router}"
    );
    assert!(router.contains("Route matches!"));
}
