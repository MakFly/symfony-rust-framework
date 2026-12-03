//! The base data collectors and the data they store.

use std::any::type_name;
use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use axum::http::{HeaderMap, HeaderName, HeaderValue, header};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use symfony_container::service;
use symfony_error::Problem;
use symfony_routing::{MatchedRoute, RouteRecorder};
use symfony_stopwatch::SECTION_EVENT;

use crate::{Collect, CollectorData, DataCollector};

/// Request and response: Symfony's `RequestDataCollector`.
#[service]
pub struct RequestDataCollector;

/// What [`RequestDataCollector`] stores, under `request`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestData {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    /// By lowercase name; credentials (`Authorization`, `Cookie`, values
    /// marked sensitive) are redacted.
    pub request_headers: BTreeMap<String, Vec<String>>,
    pub status_code: u16,
    pub status_text: String,
    /// By lowercase name; `Set-Cookie` and sensitive values are redacted.
    pub response_headers: BTreeMap<String, Vec<String>>,
    pub content_type: Option<String>,
}

impl CollectorData for RequestData {
    const NAME: &'static str = "request";
}

/// Header values that carry credentials, never stored.
const REDACTED: [HeaderName; 4] = [
    header::AUTHORIZATION,
    header::PROXY_AUTHORIZATION,
    header::COOKIE,
    header::SET_COOKIE,
];

/// A header value as the profile stores it: every copy of a header goes
/// through here, so a credential or a value marked sensitive is never
/// stored.
fn header_text(name: &HeaderName, value: &HeaderValue) -> String {
    if value.is_sensitive() || REDACTED.contains(name) {
        "[redacted]".to_owned()
    } else {
        value
            .to_str()
            .map_or_else(|_| "[non-UTF-8]".to_owned(), str::to_owned)
    }
}

/// The first value of header `name`, through [`header_text`].
fn first_header(map: &HeaderMap, name: HeaderName) -> Option<String> {
    map.get(&name).map(|value| header_text(&name, value))
}

fn headers(map: &HeaderMap) -> BTreeMap<String, Vec<String>> {
    let mut headers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, value) in map {
        headers
            .entry(name.as_str().to_owned())
            .or_default()
            .push(header_text(name, value));
    }
    headers
}

impl DataCollector for RequestDataCollector {
    fn name(&self) -> &'static str {
        RequestData::NAME
    }

    fn collect(&self, collect: &Collect<'_>) -> serde_json::Result<Value> {
        let (request, response) = (collect.request(), collect.response());
        serde_json::to_value(RequestData {
            method: request.method.to_string(),
            path: request.uri.path().to_owned(),
            query: request.uri.query().map(str::to_owned),
            request_headers: headers(&request.headers),
            status_code: response.status.as_u16(),
            status_text: response
                .status
                .canonical_reason()
                .unwrap_or_default()
                .to_owned(),
            response_headers: headers(&response.headers),
            content_type: first_header(&response.headers, header::CONTENT_TYPE),
        })
    }
}

/// The matched route and redirects: Symfony's `RouterDataCollector`.
#[service]
pub struct RouterDataCollector;

/// What [`RouterDataCollector`] stores, under `router`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterData {
    /// The matched route's name (Symfony's `_route`), `None` when no route
    /// matched.
    pub route: Option<String>,
    /// Its path as declared, prefix included.
    pub path: Option<String>,
    /// Its handler's module path.
    pub handler: Option<String>,
    /// Its placeholders, in path order (Symfony's `_route_params`).
    pub params: Vec<(String, String)>,
    /// Whether the response redirects (a 3xx with a `Location`).
    pub redirect: bool,
    /// Where it redirects to.
    pub url: Option<String>,
}

impl CollectorData for RouterData {
    const NAME: &'static str = "router";
}

impl DataCollector for RouterDataCollector {
    fn name(&self) -> &'static str {
        RouterData::NAME
    }

    fn collect(&self, collect: &Collect<'_>) -> serde_json::Result<Value> {
        let response = collect.response();
        let url = response
            .status
            .is_redirection()
            .then(|| first_header(&response.headers, header::LOCATION))
            .flatten();
        // Recorded before the handler ran, so known even if it panicked.
        let matched = collect
            .request()
            .extensions
            .get::<RouteRecorder>()
            .and_then(RouteRecorder::get)
            .or_else(|| response.extensions.get::<MatchedRoute>());
        serde_json::to_value(RouterData {
            route: matched.map(|route| route.name().to_owned()),
            path: matched.map(|route| route.info().path.to_owned()),
            handler: matched.map(|route| route.info().handler.to_owned()),
            params: matched
                .map(|route| {
                    route
                        .params()
                        .iter()
                        .map(|(name, value)| ((*name).to_owned(), value.clone()))
                        .collect()
                })
                .unwrap_or_default(),
            redirect: url.is_some(),
            url,
        })
    }
}

/// The request's stopwatch events: Symfony's `TimeDataCollector`.
#[service]
pub struct TimeDataCollector;

/// What [`TimeDataCollector`] stores, under `time`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeData {
    /// When the kernel started handling the request.
    pub start_time: SystemTime,
    /// The request's section (`__section__`), zero without a stopwatch.
    pub duration: Duration,
    /// The events of the request's section, in start order.
    pub events: Vec<TimedEvent>,
}

impl TimeData {
    /// The event `name`, if the request timed one.
    pub fn event(&self, name: &str) -> Option<&TimedEvent> {
        self.events.iter().find(|event| event.name == name)
    }
}

/// A stopwatch event as collected; times are offsets from the moment the
/// request's section opened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedEvent {
    pub name: String,
    pub category: String,
    pub start_time: Duration,
    pub end_time: Duration,
    /// The sum of its periods; one still running counts up to collection.
    pub duration: Duration,
    pub periods: Vec<TimedPeriod>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedPeriod {
    pub start: Duration,
    pub end: Duration,
}

impl CollectorData for TimeData {
    const NAME: &'static str = "time";
}

impl DataCollector for TimeDataCollector {
    fn name(&self) -> &'static str {
        TimeData::NAME
    }

    fn collect(&self, collect: &Collect<'_>) -> serde_json::Result<Value> {
        let events: Vec<TimedEvent> = collect
            .events()
            .iter()
            .map(|event| TimedEvent {
                name: event.name().to_owned(),
                category: event.category().to_owned(),
                start_time: event.start_time(),
                end_time: event.end_time(),
                duration: event.duration(),
                periods: event
                    .periods()
                    .iter()
                    .map(|period| TimedPeriod {
                        start: period.start_time(),
                        end: period.end_time(),
                    })
                    .collect(),
            })
            .collect();
        let duration = events
            .iter()
            .find(|event| event.name == SECTION_EVENT)
            .map_or(Duration::ZERO, |event| event.duration);
        serde_json::to_value(TimeData {
            start_time: collect.start_time(),
            duration,
            events,
        })
    }
}

/// The class [`FlattenException`] gives a panic.
pub const PANIC_CLASS: &str = "panic";

/// The controller's error: Symfony's `ExceptionDataCollector`.
#[service]
pub struct ExceptionDataCollector;

/// What [`ExceptionDataCollector`] stores, under `exception`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExceptionData {
    /// `None` when the request raised no error.
    pub exception: Option<FlattenException>,
}

/// An error as collected: Symfony's `FlattenException`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlattenException {
    /// The error's Rust type; `panic` for a panic, `symfony_error::Problem`
    /// for a 500 problem the handler returned.
    pub class: String,
    pub message: String,
    /// The messages of its sources, outermost first; a panic's location.
    pub trace: Vec<String>,
    /// The status of the response sent for it.
    pub status_code: u16,
}

impl CollectorData for ExceptionData {
    const NAME: &'static str = "exception";
}

impl DataCollector for ExceptionDataCollector {
    fn name(&self) -> &'static str {
        ExceptionData::NAME
    }

    fn collect(&self, collect: &Collect<'_>) -> serde_json::Result<Value> {
        let status_code = collect.response().status.as_u16();
        // An error the error layer rendered (a handler's `symfony_error::Error`,
        // a 500 problem it returned, or a panic), readable in debug mode only,
        // which is when the profiler runs; else one the kernel dispatched to
        // `kernel.exception`.
        let rendered = Problem::unhandled(&collect.response().extensions).map(|problem| {
            let class = match problem.class() {
                Some(class) => class,
                None if problem.is_panic() => PANIC_CLASS,
                None => type_name::<Problem>(),
            };
            FlattenException {
                class: class.to_owned(),
                message: problem.detail().unwrap_or_default().to_owned(),
                trace: problem.trace().unwrap_or_default().to_vec(),
                status_code,
            }
        });
        let exception = rendered.or_else(|| {
            collect.exception().map(|error| {
                let mut trace = Vec::new();
                let mut cause = error.error().source();
                while let Some(source) = cause {
                    trace.push(source.to_string());
                    cause = source.source();
                }
                FlattenException {
                    class: error.type_name().to_owned(),
                    message: error.to_string(),
                    trace,
                    status_code,
                }
            })
        });
        serde_json::to_value(ExceptionData { exception })
    }
}

/// The process's peak memory: Symfony's `MemoryDataCollector`, whose
/// `memory_get_peak_usage()` is a PHP process's peak too.
#[service]
pub struct MemoryDataCollector;

/// What [`MemoryDataCollector`] stores, under `memory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryData {
    /// Peak resident memory of the process, in bytes; `None` where the
    /// system does not tell (Linux's `/proc/self/status` `VmHWM` does).
    pub memory: Option<u64>,
}

impl CollectorData for MemoryData {
    const NAME: &'static str = "memory";
}

impl DataCollector for MemoryDataCollector {
    fn name(&self) -> &'static str {
        MemoryData::NAME
    }

    fn collect(&self, _collect: &Collect<'_>) -> serde_json::Result<Value> {
        serde_json::to_value(MemoryData {
            memory: peak_memory(),
        })
    }
}

/// `VmHWM` of `/proc/self/status`, in bytes.
fn peak_memory() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}
