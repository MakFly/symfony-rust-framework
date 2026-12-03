//! Profiler: profiles, data collectors, file storage and `debug:profiler` (US-11.7, DEV-SFR-81).
//!
//! The Symfony equivalent is the profiler of the HttpKernel component, as
//! FrameworkBundle wires it; the WebProfilerBundle (toolbar, HTML pages)
//! is `symfony-web-profiler` (US-11.8, DEV-SFR-82). The `symfony` facade turns it on with its `profiler`
//! feature, in debug mode only:
//!
//! - [`Profiler::subscribe`] registers the [`ProfilerListener`] on the HTTP
//!   kernel's events. Each profiled response carries an `X-Debug-Token`
//!   header, the token of its [`Profile`]. Once the request is over
//!   (`kernel.terminate`, where Symfony's `ProfilerListener` saves
//!   profiles), every [`DataCollector`] collects, and the profile is written
//!   to the [`ProfilerStorage`] on Tokio's blocking pool. A write failure is
//!   logged and never fails the request, whose response is already sent.
//! - Base collectors, autoconfigured services: [`RequestDataCollector`]
//!   (request and response), [`RouterDataCollector`] (matched route),
//!   [`TimeDataCollector`] (the request's stopwatch events),
//!   [`LoggerDataCollector`] (the request's log records, kept by the
//!   [`DebugLogLayer`] on the request's `symfony_log::request_span`) and
//!   [`ExceptionDataCollector`] (the controller's error: the 500 problem
//!   the error layer rendered, or the `kernel.exception` error). Another
//!   crate adds
//!   its own (database, Messenger) by implementing [`DataCollector`] on a
//!   `#[service]`: autoconfiguration tags it and [`DataCollectors`] holds it,
//!   with no line in this crate.
//! - [`MemoryDataCollector`] stores the process's peak memory (Linux).
//! - [`FileProfilerStorage`] writes one file per profile and an index, under
//!   `var/cache/<env>/profiler` in the application.
//! - A profile's collectors are read back typed: `profile.collector::<TimeData>()`
//!   deserializes what [`TimeDataCollector`] stored under `time`, where
//!   Symfony's `$profile->getCollector('time')` looks it up by string.
//! - [`DebugProfilerCommand`] (`debug:profiler`) prints a profile by its
//!   token, or lists the latest ones, as text.
//!
//! Never enable the profiler in production: as Symfony's
//! `RequestDataCollector`, a profile stores the full URL and query string
//! (a `?token=` included), the headers other than credentials
//! (`Authorization`, `Cookie`, `Set-Cookie`, values marked sensitive), and
//! in the exception and logger collectors error messages and log fields.
//!
//! As in Symfony's `test` environment (`framework.profiler.collect: false`),
//! a profiler built with `collect` off profiles only the requests that carry
//! [`EnableProfiler`] in their extensions: the test client's
//! `enable_profiler()` adds it to its next request. The client reads that
//! request's profile through the [`ProfileHandle`] the response carries.
//!
//! Differences with Symfony, each for a reason:
//! - the profile is collected once the request is over, after
//!   `kernel.terminate`'s other listeners, instead of in two steps
//!   (`collect` at `kernel.response`, `lateCollect` at `kernel.terminate`):
//!   a concurrent server has no per-request collector state to keep in
//!   between, so a collector reads everything from [`Collect`];
//! - collectors store JSON (`serde_json`) instead of PHP-serialized
//!   objects, and the index is JSON lines (`index.jsonl`) instead of CSV;
//! - there are no sub-requests, so a profile has no children and its
//!   parent is always `None`.

use std::time::SystemTime;

use axum::http::{request, response};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use symfony_container::{Tagged, autoconfigure_tag, service};
use symfony_http_kernel::KernelError;
use symfony_stopwatch::StopwatchEvent;

pub mod collectors;
mod command;
mod date;
pub mod logs;
mod profile;
mod profiler;
mod storage;

pub use collectors::{
    ExceptionData, ExceptionDataCollector, FlattenException, MemoryData, MemoryDataCollector,
    PANIC_CLASS, RequestData, RequestDataCollector, RouterData, RouterDataCollector, TimeData,
    TimeDataCollector, TimedEvent, TimedPeriod,
};
pub use command::DebugProfilerCommand;
pub use date::UtcDateTime;
pub use logs::{DebugLogLayer, LogRecord, LoggerDataCollector, LogsData};
pub use profile::{Profile, ProfileError, ProfileSummary};
pub use profiler::{EnableProfiler, ProfileHandle, Profiler, ProfilerListener};
pub use storage::{FileProfilerStorage, ProfilerStorage};

/// Collects one part of a profile: Symfony's `DataCollectorInterface`. A
/// `#[service]` implementing it is tagged `DataCollector` and joins every
/// profile.
#[autoconfigure_tag]
pub trait DataCollector: Send + Sync {
    /// The key its data is stored under in a profile (Symfony's
    /// `getName()`). Use the [`CollectorData::NAME`] of the data it stores.
    fn name(&self) -> &'static str;

    /// The data of one request, once the request is over. Runs only for the
    /// requests the profiler profiles.
    fn collect(&self, request: &Collect<'_>) -> serde_json::Result<Value>;

    /// Clears what the collector keeps between requests, if anything
    /// (Symfony's `reset()`); [`Profiler::reset`] calls it.
    fn reset(&self) {}
}

/// The data a [`DataCollector`] stores, read back typed with
/// [`Profile::collector`].
pub trait CollectorData: Serialize + DeserializeOwned {
    /// The [`DataCollector::name`] it is stored under.
    const NAME: &'static str;
}

/// Every service tagged `DataCollector`, highest priority first.
#[service]
pub struct DataCollectors {
    collectors: Tagged<dyn DataCollector>,
}

impl DataCollectors {
    pub fn iter(&self) -> impl Iterator<Item = &std::sync::Arc<dyn DataCollector>> {
        self.collectors.iter()
    }
}

/// What a [`DataCollector`] reads a request from, once it is over.
pub struct Collect<'a> {
    token: &'a str,
    start_time: SystemTime,
    request: &'a request::Parts,
    response: &'a response::Parts,
    exception: Option<&'a KernelError>,
    events: &'a [StopwatchEvent],
}

impl<'a> Collect<'a> {
    /// The profile's token.
    pub fn token(&self) -> &'a str {
        self.token
    }

    /// When the kernel started handling the request.
    pub fn start_time(&self) -> SystemTime {
        self.start_time
    }

    /// The request as the controller received it, extensions included.
    pub fn request(&self) -> &'a request::Parts {
        self.request
    }

    /// The status and headers as the kernel returned them.
    pub fn response(&self) -> &'a response::Parts {
        self.response
    }

    /// The error the controller raised (`kernel.exception`), if any.
    pub fn exception(&self) -> Option<&'a KernelError> {
        self.exception
    }

    /// The events of the request's stopwatch section, in start order.
    pub fn events(&self) -> &'a [StopwatchEvent] {
        self.events
    }
}
