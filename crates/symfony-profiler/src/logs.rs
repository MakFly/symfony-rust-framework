//! The request's log records: Symfony's `LoggerDataCollector`, fed by a
//! debug logger as Symfony's `DebugProcessor` feeds it.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use symfony_clock::Clock;
use symfony_container::service;
use symfony_log::{DEFAULT_CHANNEL, REQUEST_SPAN_NAME, REQUEST_SPAN_TARGET};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id};
use tracing::{Event, Level, Metadata, Subscriber};
use tracing_subscriber::Registry;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

use crate::{Collect, CollectorData, DataCollector};

/// Keeps the records logged inside each request span
/// ([`symfony_log::request_span`]), for [`LoggerDataCollector`]: Symfony's
/// `DebugLogger`. The `symfony` facade adds it to the log layer when the
/// profiler runs. Records logged outside a request span, or in a task the
/// request spawned without its span, are not kept.
pub struct DebugLogLayer {
    clock: Arc<dyn Clock>,
}

impl DebugLogLayer {
    /// Timestamps the records with `clock`.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self { clock }
    }
}

/// The records of one request, kept on its request span and, once the
/// profiler picked the request, in its extensions.
#[derive(Clone, Default)]
pub(crate) struct RequestLogs(Arc<Mutex<Vec<LogRecord>>>);

fn is_request(metadata: &Metadata<'_>) -> bool {
    metadata.is_span()
        && metadata.name() == REQUEST_SPAN_NAME
        && metadata.target() == REQUEST_SPAN_TARGET
}

impl RequestLogs {
    /// The records of the request span around the running code, when the
    /// global subscriber is a `tracing_subscriber` registry with a
    /// [`DebugLogLayer`].
    pub(crate) fn current() -> Option<Self> {
        tracing::Span::current()
            .with_subscriber(|(id, dispatch)| {
                let registry = dispatch.downcast_ref::<Registry>()?;
                let span = registry.span(id)?;
                let request = span.scope().find(|span| is_request(span.metadata()))?;
                request.extensions().get::<RequestLogs>().cloned()
            })
            .flatten()
    }
}

impl<S> Layer<S> for DebugLogLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        if is_request(attrs.metadata())
            && let Some(span) = ctx.span(id)
        {
            span.extensions_mut().insert(RequestLogs::default());
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let Some(logs) = ctx
            .event_scope(event)
            .and_then(|mut scope| scope.find(|span| is_request(span.metadata())))
            .and_then(|span| span.extensions().get::<RequestLogs>().cloned())
        else {
            return;
        };
        let mut fields = Fields::default();
        event.record(&mut fields);
        let channel = match fields.context.remove("channel") {
            Some(Value::String(channel)) => channel,
            Some(other) => other.to_string(),
            None => DEFAULT_CHANNEL.to_owned(),
        };
        let metadata = event.metadata();
        let record = LogRecord {
            timestamp: self.clock.now(),
            level: metadata.level().to_string(),
            channel,
            target: metadata.target().to_owned(),
            message: fields.message,
            context: fields.context,
        };
        logs.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(record);
    }
}

/// An event's message and other fields.
#[derive(Default)]
struct Fields {
    message: String,
    context: BTreeMap<String, Value>,
}

impl Fields {
    fn insert(&mut self, field: &Field, value: Value) {
        match (field.name(), value) {
            ("message", Value::String(message)) => self.message = message,
            (name, value) => {
                self.context.insert(name.to_owned(), value);
            }
        }
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.insert(field, Value::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.insert(field, Value::from(value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.insert(field, Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.insert(field, Value::from(value));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.insert(field, Value::from(value));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.insert(field, Value::from(format!("{value:?}")));
    }
}

/// The request's log records: Symfony's `LoggerDataCollector`.
#[service]
pub struct LoggerDataCollector;

/// What [`LoggerDataCollector`] stores, under `logger`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogsData {
    /// In the order they were logged.
    pub logs: Vec<LogRecord>,
    /// Records of level `ERROR` (Symfony's `countErrors`).
    pub error_count: usize,
    /// Records of level `WARN` (Symfony's `countWarnings`).
    pub warning_count: usize,
}

/// One log record as collected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogRecord {
    pub timestamp: SystemTime,
    /// `ERROR`, `WARN`, `INFO`, `DEBUG` or `TRACE`.
    pub level: String,
    /// The event's `channel` field, else `app`.
    pub channel: String,
    pub target: String,
    pub message: String,
    /// The event's other fields.
    pub context: BTreeMap<String, Value>,
}

impl CollectorData for LogsData {
    const NAME: &'static str = "logger";
}

impl DataCollector for LoggerDataCollector {
    fn name(&self) -> &'static str {
        LogsData::NAME
    }

    fn collect(&self, collect: &Collect<'_>) -> serde_json::Result<Value> {
        let logs = collect
            .request()
            .extensions
            .get::<RequestLogs>()
            .map(|logs| logs.0.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .unwrap_or_default();
        let count = |level: Level| {
            let level = level.to_string();
            logs.iter().filter(|record| record.level == level).count()
        };
        serde_json::to_value(LogsData {
            error_count: count(Level::ERROR),
            warning_count: count(Level::WARN),
            logs,
        })
    }
}
