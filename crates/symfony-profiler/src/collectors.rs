//! The base data collectors and the data they store.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use axum::http::{HeaderMap, HeaderName, header};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use symfony_container::service;
use symfony_error::Problem;
use symfony_routing::MatchedRoute;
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

fn headers(map: &HeaderMap) -> BTreeMap<String, Vec<String>> {
    let mut headers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, value) in map {
        let value = if value.is_sensitive() || REDACTED.contains(name) {
            "[redacted]".to_owned()
        } else {
            value
                .to_str()
                .map_or_else(|_| "[non-UTF-8]".to_owned(), str::to_owned)
        };
        headers
            .entry(name.as_str().to_owned())
            .or_default()
            .push(value);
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
            content_type: response
                .headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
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
            .then(|| response.headers.get(header::LOCATION))
            .flatten()
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let matched = response.extensions.get::<MatchedRoute>();
        serde_json::to_value(RouterData {
            route: matched.map(|route| route.name().to_owned()),
            path: matched.map(|route| route.info.path.to_owned()),
            handler: matched.map(|route| route.info.handler.to_owned()),
            params: matched
                .map(|route| {
                    route
                        .params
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
    /// The error's Rust type; `panic` for a panic.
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
        // An error the error layer rendered (a handler's `symfony_error::Error`
        // or a panic), readable in debug mode only, which is when the
        // profiler runs; else one the kernel dispatched to `kernel.exception`.
        let rendered =
            Problem::unhandled(&collect.response().extensions).map(|problem| FlattenException {
                class: problem.class().unwrap_or("panic").to_owned(),
                message: problem.detail().unwrap_or_default().to_owned(),
                trace: problem.trace().unwrap_or_default().to_vec(),
                status_code,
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
