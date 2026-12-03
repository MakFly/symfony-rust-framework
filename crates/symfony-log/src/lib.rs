//! Log output: JSON in prod, human-readable in dev, level from the environment (US-11.2, DEV-SFR-64).
//!
//! The Symfony equivalent is Monolog and its formatters. [`layer`] returns a
//! `tracing-subscriber` layer to add to the application's registry, next to
//! the OpenTelemetry layer of `symfony-telemetry`:
//!
//! - [`LogFormat::Json`] writes one JSON object per line (prod, for a log
//!   collector); [`LogFormat::Text`] writes one compact human-readable line
//!   per event (dev). The caller picks the format, usually from `APP_ENV`.
//! - The level comes from the [`LEVEL_VAR`] environment variable (`LOG_LEVEL`),
//!   in `RUST_LOG` filter syntax (`debug`, `info,sqlx=warn`, ...). Unset, it
//!   is [`DEFAULT_LEVEL`]. [`filter`] takes the variable through an injectable
//!   lookup: pass `std::env::var` in the application, a closure in tests.
//! - Every line carries a `trace_id`: the trace id of the active OpenTelemetry
//!   context (`opentelemetry::Context::current()`), which the
//!   `tracing-opentelemetry` layer sets while one of its spans is entered.
//!   When no valid OpenTelemetry context is active (no OpenTelemetry layer, or
//!   an event outside any span), the field is still written, as `null` in JSON
//!   and `-` in text. No id is invented: a line either names the real trace or
//!   says it has none.

use std::env::VarError;
use std::fmt;

use opentelemetry::trace::{TraceContextExt, TraceId};
use tracing::{Event, Subscriber};
use tracing_subscriber::fmt::format::{self, Format, Json, JsonFields, Writer};
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, MakeWriter};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{EnvFilter, Layer};

/// Environment variable holding the log filter, in `RUST_LOG` syntax.
pub const LEVEL_VAR: &str = "LOG_LEVEL";

/// Filter used when [`LEVEL_VAR`] is unset.
pub const DEFAULT_LEVEL: &str = "info";

/// Output format of the log lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    /// One JSON object per line, for a log collector (prod).
    Json,
    /// One compact human-readable line per event (dev).
    Text,
}

/// Error raised while reading the log configuration.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    /// The variable holds bytes that are not valid UTF-8.
    #[error("{LEVEL_VAR} is not valid UTF-8")]
    NotUnicode,
    /// The variable is not a valid filter.
    #[error("{LEVEL_VAR}={value:?} is not a valid log filter: {reason}")]
    InvalidFilter {
        /// The rejected value.
        value: String,
        /// Why the parser rejected it.
        reason: String,
    },
}

/// Builds the log filter from [`LEVEL_VAR`], read through `lookup`.
///
/// Pass `std::env::var` to read the process environment.
pub fn filter(
    lookup: impl FnOnce(&str) -> Result<String, VarError>,
) -> Result<EnvFilter, LogError> {
    let value = match lookup(LEVEL_VAR) {
        Ok(value) => value,
        Err(VarError::NotPresent) => DEFAULT_LEVEL.to_owned(),
        Err(VarError::NotUnicode(_)) => return Err(LogError::NotUnicode),
    };
    EnvFilter::builder()
        .parse(&value)
        .map_err(|error| LogError::InvalidFilter {
            reason: error.to_string(),
            value,
        })
}

/// Builds the log layer: `format` lines, filtered by `filter`, written to `writer`.
///
/// The filter applies to this layer only, so the OpenTelemetry layer still
/// sees every span.
pub fn layer<S, W>(
    format: LogFormat,
    filter: EnvFilter,
    writer: W,
) -> Box<dyn Layer<S> + Send + Sync>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let base = tracing_subscriber::fmt::layer().with_writer(writer);
    match format {
        LogFormat::Json => base
            .fmt_fields(JsonFields::new())
            .event_format(JsonWithTraceId(format::format().json().flatten_event(true)))
            .with_filter(filter)
            .boxed(),
        LogFormat::Text => base
            .event_format(TextWithTraceId(format::format().compact()))
            .with_filter(filter)
            .boxed(),
    }
}

/// Trace id of the active OpenTelemetry context, if it is valid.
fn current_trace_id() -> Option<TraceId> {
    let context = opentelemetry::Context::current();
    let span_context = context.span().span_context().clone();
    span_context.is_valid().then(|| span_context.trace_id())
}

/// JSON formatter that adds `trace_id` as the first key of each object.
struct JsonWithTraceId(Format<Json>);

impl<S, N> FormatEvent<S, N> for JsonWithTraceId
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let mut line = String::new();
        self.0.format_event(ctx, Writer::new(&mut line), event)?;
        // The JSON formatter always writes one object, so the line starts with `{`.
        let rest = line.strip_prefix('{').ok_or(fmt::Error)?;
        match current_trace_id() {
            Some(id) => write!(writer, "{{\"trace_id\":\"{id}\",")?,
            None => write!(writer, "{{\"trace_id\":null,")?,
        }
        writer.write_str(rest)
    }
}

/// Compact text formatter that starts each line with `trace_id=<id>`.
struct TextWithTraceId(Format<format::Compact>);

impl<S, N> FormatEvent<S, N> for TextWithTraceId
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        match current_trace_id() {
            Some(id) => write!(writer, "trace_id={id} ")?,
            None => write!(writer, "trace_id=- ")?,
        }
        self.0.format_event(ctx, writer, event)
    }
}
