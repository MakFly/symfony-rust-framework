//! Log output: JSON in prod, human-readable in dev, level from the environment (US-11.2, DEV-SFR-64).
//!
//! The Symfony equivalent is Monolog and its formatters. [`layer`] returns a
//! `tracing-subscriber` layer to add to the application's registry, next to
//! the OpenTelemetry layer of `symfony-telemetry`:
//!
//! - [`LogFormat::Json`] writes one JSON object per line (prod, for a log
//!   collector); [`LogFormat::Text`] writes one human-readable line per event
//!   (dev), with control characters escaped (`\n`, `\u{1b}`, ...) so an event
//!   never spans two lines and cannot drive the terminal.
//!   The caller picks the format, usually from `APP_ENV`.
//! - The level comes from the [`LEVEL_VAR`] environment variable (`LOG_LEVEL`),
//!   in `RUST_LOG` filter syntax (`debug`, `info,sqlx=warn`, ...). Unset, it
//!   is [`DEFAULT_LEVEL`]. [`filter`] takes the variable through an injectable
//!   lookup: pass `std::env::var` in the application, a closure in tests.
//! - Every line carries a `trace_id`. For an event with an explicit
//!   `parent: span`, it is that span's OpenTelemetry trace id, read from the
//!   `tracing-opentelemetry` layer. For any other event, it is the trace id of
//!   the active OpenTelemetry context (`opentelemetry::Context::current()`),
//!   which that layer sets while one of its spans is entered (its default
//!   context activation) and which middleware may also attach by hand. The
//!   log filter plays no part in it: a `warn!` inside an `info` span keeps
//!   the trace. When there is no valid trace (no OpenTelemetry layer, an
//!   event outside any span, `parent: None`), the key is still written, as
//!   `null` in JSON and `-` in text. No id is invented.
//! - Limit, explicit `parent:` only: reading another span's context needs the
//!   subscriber's `Dispatch` (`tracing_opentelemetry::get_otel_context`; the
//!   span data itself is private to that crate). The layer receives it when
//!   the subscriber is installed directly (`set_global_default(subscriber)`,
//!   `with_default(subscriber, ..)`, `Dispatch::new(subscriber)`).
//!   `tracing-core` does not pass it through an `Arc` or `Box` wrapper; then
//!   only a global default is reachable, and only while no scoped default
//!   (`with_default`) exists in the process. Otherwise such an event logs
//!   `trace_id: null`, never the id of the current span. Install the
//!   subscriber unwrapped. Events without `parent:` are not affected.
//! - The `timestamp` (RFC 3339, UTC, microseconds) comes from the
//!   [`Clock`] given to [`layer`], so a test with a `MockClock` gets fixed
//!   timestamps.
//! - A line holds `timestamp`, `level`, `target`, `trace_id` and the event's
//!   own fields, nothing else. Span fields are never written, so an argument
//!   captured by `#[tracing::instrument]` (a password, a token) does not leak
//!   into the logs; the span is reached through `trace_id`. An event field
//!   whose name is one of those four keys, or starts with `field.`, is
//!   written as `field.<name>`, so no two fields share a key. An error field
//!   is written with its `source()` chain: `outer: cause: root cause`.
//! - Each line is written with one call on the thread that emits the event.
//!   Pass a writer that does not block: `std::io::stdout` stalls the emitting
//!   thread (a Tokio worker) whenever the reader of the pipe is slow.

use std::env::VarError;
use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use opentelemetry::trace::{TraceContextExt, TraceId};
use serde_json::{Map, Value};
use symfony_clock::Clock;
use tracing::dispatcher::WeakDispatch;
use tracing::field::{Field, Visit};
use tracing::{Dispatch, Event, Subscriber};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{EnvFilter, Layer};

/// Environment variable holding the log filter, in `RUST_LOG` syntax.
pub const LEVEL_VAR: &str = "LOG_LEVEL";

/// Filter used when [`LEVEL_VAR`] is unset.
pub const DEFAULT_LEVEL: &str = "info";

/// Keys the logger writes itself; an event field with one of these names, or
/// one starting with `field.`, is written as `field.<name>`.
const RESERVED: [&str; 4] = ["timestamp", "level", "target", "trace_id"];

/// Output format of the log lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    /// One JSON object per line, for a log collector (prod).
    Json,
    /// One human-readable line per event (dev).
    Text,
}

/// Error raised while reading the log configuration.
///
/// It never contains the rejected value, which may be a misplaced secret.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    /// The variable holds bytes that are not valid UTF-8.
    #[error("{LEVEL_VAR} is not valid UTF-8")]
    NotUnicode,
    /// The variable is not a valid filter.
    #[error(
        "{LEVEL_VAR} is not a valid log filter (expected RUST_LOG syntax, such as `info` or `info,app=debug`)"
    )]
    InvalidFilter,
}

/// Builds the log filter from [`LEVEL_VAR`], read through `lookup`.
///
/// Pass `std::env::var` to read the process environment.
pub fn filter(
    lookup: impl FnOnce(&'static str) -> Result<String, VarError>,
) -> Result<EnvFilter, LogError> {
    let value = match lookup(LEVEL_VAR) {
        Ok(value) => value,
        Err(VarError::NotPresent) => DEFAULT_LEVEL.to_owned(),
        Err(VarError::NotUnicode(_)) => return Err(LogError::NotUnicode),
    };
    EnvFilter::builder()
        .parse(&value)
        .map_err(|_| LogError::InvalidFilter)
}

/// Builds the log layer: `format` lines, filtered by `filter`, written to
/// `writer`, timestamped by `clock`.
///
/// The filter applies to this layer only, so the OpenTelemetry layer still
/// sees every span.
pub fn layer<S, W>(
    format: LogFormat,
    filter: EnvFilter,
    writer: W,
    clock: Arc<dyn Clock>,
) -> Box<dyn Layer<S> + Send + Sync>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    LogLayer {
        format,
        writer,
        clock,
        dispatch: OnceLock::new(),
    }
    .with_filter(filter)
    .boxed()
}

struct LogLayer<W> {
    format: LogFormat,
    writer: W,
    clock: Arc<dyn Clock>,
    /// The subscriber this layer belongs to, needed to read the context of
    /// an explicit parent span. `tracing-core` does not forward the
    /// registration through `Box` or `Arc`, so it may stay empty.
    dispatch: OnceLock<WeakDispatch>,
}

impl<W> LogLayer<W> {
    /// Trace id of `event`, if it belongs to a valid OpenTelemetry trace.
    fn trace_id(&self, event: &Event<'_>) -> Option<TraceId> {
        let context = if event.is_root() {
            return None;
        } else if let Some(parent) = event.parent() {
            // Without a registered dispatch (an `Arc` or `Box` wrapper hides
            // `on_register_dispatch`), fall back to the default one. That is
            // the global subscriber only while no scoped default exists;
            // otherwise it is `Dispatch::none()` and the id is `null` (see the
            // limit in the crate docs).
            let dispatch = match self.dispatch.get().and_then(WeakDispatch::upgrade) {
                Some(dispatch) => dispatch,
                None => tracing::dispatcher::get_default(Dispatch::clone),
            };
            tracing_opentelemetry::get_otel_context(parent, &dispatch)?
        } else {
            opentelemetry::Context::current()
        };
        let span_context = context.span().span_context().clone();
        span_context.is_valid().then(|| span_context.trace_id())
    }
}

impl<S, W> Layer<S> for LogLayer<W>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'w> MakeWriter<'w> + 'static,
{
    fn on_register_dispatch(&self, dispatch: &Dispatch) {
        // The layer belongs to a single subscriber, so it is set once.
        let _ = self.dispatch.set(dispatch.downgrade());
    }

    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let trace_id = self.trace_id(event);
        let timestamp = rfc3339(self.clock.now());
        let mut fields = Fields::default();
        event.record(&mut fields);
        let metadata = event.metadata();

        let mut line = match self.format {
            LogFormat::Json => {
                let mut object = Map::new();
                object.insert("timestamp".into(), timestamp.into());
                object.insert("level".into(), metadata.level().as_str().into());
                object.insert("target".into(), metadata.target().into());
                object.insert(
                    "trace_id".into(),
                    trace_id.map_or(Value::Null, |id| id.to_string().into()),
                );
                for (name, value) in fields.0 {
                    object.insert(field_key(name), value);
                }
                Value::Object(object).to_string()
            }
            LogFormat::Text => {
                let mut line = match trace_id {
                    Some(id) => format!("trace_id={id}"),
                    None => "trace_id=-".to_owned(),
                };
                let _ = write!(
                    line,
                    " {timestamp} {:>5} {}:",
                    metadata.level(),
                    metadata.target()
                );
                for (name, value) in fields.0 {
                    match (name, value) {
                        ("message", Value::String(message)) => {
                            let _ = write!(line, " {message}");
                        }
                        (name, value) => {
                            let _ = write!(line, " {}={value}", field_key(name));
                        }
                    }
                }
                let mut escaped = String::with_capacity(line.len());
                for c in line.chars() {
                    if c.is_control() {
                        escaped.extend(c.escape_default());
                    } else {
                        escaped.push(c);
                    }
                }
                escaped
            }
        };
        line.push('\n');
        // A failing log sink must not take the application down.
        let _ = self
            .writer
            .make_writer_for(metadata)
            .write_all(line.as_bytes());
    }
}

/// `time` as RFC 3339 in UTC with microseconds: `2023-11-14T22:13:20.000000Z`.
fn rfc3339(time: SystemTime) -> String {
    let micros = match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_micros() as i128,
        Err(before) => -(before.duration().as_micros() as i128),
    };
    let seconds = micros.div_euclid(1_000_000);
    let days = seconds.div_euclid(86_400);
    let second_of_day = seconds.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i128::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:06}Z",
        second_of_day / 3_600,
        second_of_day / 60 % 60,
        second_of_day % 60,
        micros.rem_euclid(1_000_000),
    )
}

/// Output key of the event field `name`.
fn field_key(name: &str) -> String {
    if RESERVED.contains(&name) || name.starts_with("field.") {
        format!("field.{name}")
    } else {
        name.to_owned()
    }
}

/// The event's own fields, in declaration order.
#[derive(Default)]
struct Fields(Vec<(&'static str, Value)>);

impl Visit for Fields {
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.push((field.name(), value.into()));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.push((field.name(), value.into()));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.push((field.name(), value.into()));
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        let mut text = value.to_string();
        let mut source = value.source();
        while let Some(cause) = source {
            let _ = write!(text, ": {cause}");
            source = cause.source();
        }
        self.0.push((field.name(), text.into()));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.push((field.name(), value.into()));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push((field.name(), value.into()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name(), format!("{value:?}").into()));
    }
}
