//! An application with the `profiler` feature, and a data collector of its
//! own.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use symfony::axum::extract::State;
use symfony::clock::Clock;
use symfony::container::service;
use symfony::http_kernel::KernelError;
use symfony::profiler::{Collect, CollectorData, DataCollector};
use symfony::routing::{Routes, route, routes};
use symfony::stopwatch::Stopwatch;

include!(concat!(env!("OUT_DIR"), "/container.rs"));

/// Works 7 ms of the container's clock under the stopwatch event `work`.
#[route(GET, "/timed/{id}", name = "timed")]
pub async fn timed(State(container): State<Arc<Container>>) -> &'static str {
    let stopwatch = container.get::<Stopwatch>();
    stopwatch.start("work", "app");
    container
        .get::<dyn Clock>()
        .sleep(Duration::from_millis(7))
        .await;
    stopwatch.stop("work").expect("started above");
    "done"
}

#[derive(Debug)]
pub struct Rejected;

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the payment was rejected")
    }
}

impl std::error::Error for Rejected {}

#[route(GET, "/fail", name = "fail")]
pub async fn fail() -> Result<String, KernelError> {
    Err(Rejected.into())
}

/// An error the error layer renders as a 500 problem.
#[route(GET, "/broken", name = "broken")]
pub async fn broken() -> Result<String, symfony::error::Error> {
    Err(Rejected.into())
}

/// Logs on two channels.
#[route(GET, "/logged", name = "logged")]
pub async fn logged() -> &'static str {
    tracing::info!(order = 7, "order received");
    tracing::warn!(channel = "billing", "card about to expire");
    "logged"
}

/// An HTML page: the debug toolbar is injected before its `</body>`.
#[route(GET, "/page", name = "page")]
pub async fn page() -> symfony::axum::response::Html<&'static str> {
    symfony::axum::response::Html("<!DOCTYPE html><html><body><p>Hello</p></body></html>")
}

pub fn routes() -> Routes<Arc<Container>> {
    routes![timed, fail, broken, logged, page]
}

/// A collector of the application: autoconfigured, the profiler needs no
/// change for it. Counts the profiles it collected.
#[service]
pub struct CountingCollector {
    #[autowire(default)]
    calls: AtomicUsize,
}

impl CountingCollector {
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

/// What [`CountingCollector`] stores, under `counting`.
#[derive(Debug, Serialize, Deserialize)]
pub struct CountingData {
    /// How many profiles the collector had collected, this one included.
    pub call: usize,
}

impl CollectorData for CountingData {
    const NAME: &'static str = "counting";
}

impl DataCollector for CountingCollector {
    fn name(&self) -> &'static str {
        CountingData::NAME
    }

    fn collect(&self, _: &Collect<'_>) -> serde_json::Result<Value> {
        // `symfony/tests/facade.rs` slows the collection down to stop the
        // server while a profile is still being collected.
        if let Some(millis) = std::env::var("PROFILER_SLOW_COLLECT_MS")
            .ok()
            .and_then(|millis| millis.parse().ok())
        {
            std::thread::sleep(Duration::from_millis(millis));
        }
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        serde_json::to_value(CountingData { call })
    }
}
