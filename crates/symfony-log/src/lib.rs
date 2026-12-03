//! Log output: JSON in prod, human-readable in dev, level from the environment (US-11.2, DEV-SFR-64); non-blocking writer (US-1.0, DEV-SFR-78).
//!
//! The Symfony equivalent is Monolog and its formatters. [`layer`] returns a
//! `tracing-subscriber` layer to add to the application's registry:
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
//! - The `timestamp` (RFC 3339, UTC, microseconds) comes from the
//!   [`Clock`] given to [`layer`], so a test with a `MockClock` gets fixed
//!   timestamps.
//! - A line holds `timestamp`, `level`, `target` and the event's own fields,
//!   nothing else. Span fields are never written, so an argument captured by
//!   `#[tracing::instrument]` (a password, a token) does not leak into the
//!   logs. An event field whose name is one of those three keys, or starts
//!   with `field.`, is written as `field.<name>`, so no two fields share a
//!   key. An error field is written with its `source()` chain:
//!   `outer: cause: root cause`.
//! - Each line is written with one call on the thread that emits the event.
//!   Pass a writer that does not block: `std::io::stdout` stalls the emitting
//!   thread (a Tokio worker) whenever the reader of the pipe is slow.
//!   [`non_blocking`] wraps a sink so the line goes to a queue and a
//!   dedicated thread writes it.

use std::env::VarError;
use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use symfony_clock::Clock;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{EnvFilter, Layer};

pub use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};

/// Environment variable holding the log filter, in `RUST_LOG` syntax.
pub const LEVEL_VAR: &str = "LOG_LEVEL";

/// Filter used when [`LEVEL_VAR`] is unset.
pub const DEFAULT_LEVEL: &str = "info";

/// Keys the logger writes itself; an event field with one of these names, or
/// one starting with `field.`, is written as `field.<name>`.
const RESERVED: [&str; 3] = ["timestamp", "level", "target"];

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

/// Wraps `sink` (stderr, a file) so writing a log line never blocks the
/// thread that emits it: the line is queued and a dedicated thread writes it
/// to `sink`. Built on `tracing-appender`'s non-blocking writer:
///
/// - the queue holds 128 000 lines; when it is full (the sink is slower than
///   the application, or stopped), new lines are dropped, never waited for;
/// - the returned [`WorkerGuard`] must live until the process ends. Dropping
///   it flushes the queue to `sink`, waiting at most about 1.1 s (0.1 s to
///   signal the writer thread, 1 s for it to finish); lines still queued
///   after that are lost. When even the signal times out, `tracing-appender`
///   prints a line to stdout saying so;
/// - a process that exits without dropping the guard (`std::process::exit`,
///   an abort) loses the queued lines.
pub fn non_blocking<W: std::io::Write + Send + 'static>(sink: W) -> (NonBlocking, WorkerGuard) {
    tracing_appender::non_blocking(sink)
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
/// The filter applies to this layer only, so other layers of the registry
/// still see every span.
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
    }
    .with_filter(filter)
    .boxed()
}

struct LogLayer<W> {
    format: LogFormat,
    writer: W,
    clock: Arc<dyn Clock>,
}

impl<S, W> Layer<S> for LogLayer<W>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'w> MakeWriter<'w> + 'static,
{
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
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
                for (name, value) in fields.0 {
                    object.insert(field_key(name), value);
                }
                Value::Object(object).to_string()
            }
            LogFormat::Text => {
                let mut line =
                    format!("{timestamp} {:>5} {}:", metadata.level(), metadata.target());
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
