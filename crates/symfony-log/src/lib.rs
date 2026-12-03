//! Monolog-style logs: channels, handlers, processors, formatters and recipes (US-11.6, DEV-SFR-80); level from the environment (US-11.2, DEV-SFR-64); non-blocking writer (US-1.0, DEV-SFR-78).
//!
//! The Symfony equivalent is Monolog and MonologBundle. Code logs with the
//! `tracing` macros; [`Monolog::layer`] returns a `tracing-subscriber`
//! layer that turns each event into a [`Record`], runs the [`Processor`]s
//! on it and hands it to every [`Handler`] that accepts it.
//!
//! # Channels
//!
//! A record's channel is the event's `channel` field, `app` when it has
//! none. A field rather than the target: a `tracing` target is a constant
//! of the call site, while the channel of a [`Logger`] is a value the
//! container injects; the target keeps saying which module logged.
//!
//! - [`channels!`]`("mailer")` declares channels (Symfony's
//!   `monolog.channels`), in the application's `config/packages/monolog.rs`
//!   or a provider crate. `app` is always declared.
//! - A `#[service]` field `#[autowire(channel = "mailer")] logger: Logger`
//!   receives the logger of that channel (`#[WithMonologChannel]`). The
//!   application's build script checks the channel: an undeclared one is a
//!   `compile_error!` naming the service and the declared channels.
//! - [`info!`]`(self.logger, user = 42, "sent")` is
//!   `tracing::info!(channel = "mailer", user = 42, "sent")`; the other
//!   levels have their macro too.
//!
//! # Handlers
//!
//! [`Handler::stream`] (stdout, stderr, a file or a writer),
//! [`Handler::rotating_file`] (one file per day, the oldest deleted) and
//! [`Handler::fingers_crossed`] (a request's records kept until one reaches
//! the action level). Each one has a lowest level and accepts all channels,
//! some ([`Channels::Only`]) or all but some ([`Channels::Except`], Monolog's
//! `'!event'`), and writes with a [`Formatter`]: `Line` or `Json`.
//!
//! A request is the nearest [`request_span`] around an event: the kernel
//! opens one per HTTP request. What `fingers_crossed` keeps and what
//! processors store in their `request` state live in that span and are
//! dropped with it. The layer records request spans whatever `LOG_LEVEL`
//! says, so that state never depends on the filter. Events outside any
//! request span share one process-wide state.
//!
//! # Processors
//!
//! A [`Processor`] adds `extra` data to every record before the handlers
//! see it; [`UidProcessor`] adds a request id. Write one by implementing
//! the trait.
//!
//! # Recipes
//!
//! [`Monolog::dev`], [`Monolog::test`] and [`Monolog::prod`] are the
//! defaults of the `symfony/monolog-bundle` recipe.
//!
//! # Level and lines
//!
//! - [`filter`] reads the [`LEVEL_VAR`] environment variable (`LOG_LEVEL`),
//!   in `RUST_LOG` filter syntax (`debug`, `info,sqlx=warn`, ...), through
//!   an injectable lookup; unset, it is [`DEFAULT_LEVEL`]. It filters
//!   events before any handler, which then applies its own level.
//! - The `timestamp` (RFC 3339, UTC, microseconds) comes from the
//!   [`Clock`](symfony_clock::Clock) given to [`Monolog::layer`], so a test
//!   with a `MockClock` gets fixed timestamps and fixed rotation dates.
//! - A line holds `timestamp`, `level`, `channel`, `target`, the event's
//!   own fields and the processors' `extra`, nothing else. Span fields are
//!   never written, so an argument captured by `#[tracing::instrument]` (a
//!   password, a token) does not leak into the logs. An event field whose
//!   name is one of those keys, or starts with `field.` or `extra.`, is
//!   written as `field.<name>`. An error field is written with its
//!   `source()` chain: `outer: cause: root cause`. `Line` escapes control
//!   characters (`\n`, `\u{1b}`, ...), so a record never spans two lines.
//! - Stdout, stderr and files are written through [`non_blocking`] queues:
//!   a slow reader never blocks the thread that logs.

mod format;
mod logger;
mod monolog;
mod rotating;

use std::env::VarError;
use std::path::PathBuf;

use tracing_subscriber::EnvFilter;

pub use format::Formatter;
/// The per-request state a [`Processor`] receives.
pub use http::Extensions;
pub use logger::Logger;
pub use monolog::{
    Channels, FingersCrossed, Handler, LogGuard, Monolog, Processor, Record, Stream, UidProcessor,
};
pub use tracing::Level;
pub use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};

#[doc(hidden)]
pub mod __private {
    pub use tracing;
}

/// The channel of an event without a `channel` field.
pub const DEFAULT_CHANNEL: &str = "app";

/// The event field holding an HTTP status code, which
/// [`FingersCrossed::excluded_http_codes`] reads.
pub const STATUS_FIELD: &str = "status";

/// Name of the [`request_span`].
pub const REQUEST_SPAN_NAME: &str = "request";

/// Target of the [`request_span`].
pub const REQUEST_SPAN_TARGET: &str = "symfony::request";

/// Level of the [`request_span`]; the layer records it whatever the filter.
pub const REQUEST_SPAN_LEVEL: Level = Level::INFO;

/// The span of one request (an HTTP request, a message): the layer keeps
/// the request's state (`fingers_crossed` buffers, processor state) on it,
/// identified by its name and target. Run the request inside it:
/// `next.run(request).instrument(request_span())`.
pub fn request_span() -> tracing::Span {
    tracing::span!(
        target: REQUEST_SPAN_TARGET,
        REQUEST_SPAN_LEVEL,
        REQUEST_SPAN_NAME
    )
}

/// Environment variable holding the log filter, in `RUST_LOG` syntax.
pub const LEVEL_VAR: &str = "LOG_LEVEL";

/// Filter used when [`LEVEL_VAR`] is unset: the recipes' handlers log
/// from `debug`.
pub const DEFAULT_LEVEL: &str = "debug";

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
    /// A log file or its directory cannot be opened.
    #[error("cannot open the log file {}", path.display())]
    File {
        path: PathBuf,
        source: std::io::Error,
    },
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
