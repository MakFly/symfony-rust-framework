//! Handlers, processors and the layer that drives them.

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use http::Extensions;
use serde_json::{Map, Value};
use symfony_clock::Clock;
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record as SpanValues};
use tracing::subscriber::Interest;
use tracing::{Event, Level, Metadata, Subscriber};
use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};
use tracing_subscriber::layer::{Context, Filter};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{EnvFilter, Layer};

use crate::format::{Fields, Formatter, rfc3339};
use crate::rotating::RotatingFile;
use crate::{DEFAULT_CHANNEL, LogError, REQUEST_SPAN_NAME, REQUEST_SPAN_TARGET, STATUS_FIELD};

/// One log event as handlers and processors see it (Monolog's `LogRecord`).
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    /// From the [`Clock`] given to [`Monolog::layer`].
    pub timestamp: SystemTime,
    pub level: Level,
    /// The event's `channel` field, else `app`.
    pub channel: String,
    /// The event's target, its module path unless set.
    pub target: &'static str,
    /// The event's own fields in declaration order, the message included
    /// (Monolog's context); `channel` is not one of them.
    pub fields: Vec<(&'static str, Value)>,
    /// What processors add (Monolog's extra).
    pub extra: Map<String, Value>,
}

impl Record {
    /// The value of the event field `name`.
    pub fn field(&self, name: &str) -> Option<&Value> {
        self.fields
            .iter()
            .find(|(field, _)| *field == name)
            .map(|(_, value)| value)
    }
}

/// Adds data to every record before the handlers see it (Monolog's
/// processors). Register one with [`Monolog::processor`].
///
/// `request` holds values kept for the request the event belongs to (its
/// nearest [`request_span`](crate::request_span)), or for the process
/// outside any request; it is dropped
/// with the request. A processor must not log: the request's state is
/// locked while it runs.
pub trait Processor: Send + Sync + 'static {
    fn process(&self, record: &mut Record, request: &mut Extensions);
}

/// Adds `extra.uid`, 7 hexadecimal characters drawn once per request
/// (Monolog's `UidProcessor`, reset between requests): every line of one
/// request carries the same id.
pub struct UidProcessor;

#[derive(Clone)]
struct Uid(String);

impl Processor for UidProcessor {
    fn process(&self, record: &mut Record, request: &mut Extensions) {
        let uid = request.get_or_insert_with(|| {
            let mut uid = uuid::Uuid::new_v4().simple().to_string();
            uid.truncate(7);
            Uid(uid)
        });
        record.extra.insert("uid".into(), uid.0.clone().into());
    }
}

/// Where a `stream` handler writes.
pub enum Stream {
    Stdout,
    Stderr,
    /// Appends to the file, created with its directory if needed.
    File(PathBuf),
    /// Writes on the thread that logs; for tests, or a writer that does
    /// not block, such as one from [`non_blocking`](crate::non_blocking).
    Writer(Box<dyn Write + Send>),
}

impl Stream {
    /// [`Stream::Writer`].
    pub fn writer(writer: impl Write + Send + 'static) -> Self {
        Self::Writer(Box::new(writer))
    }

    /// Whether the stream is a terminal that takes colors: stdout or
    /// stderr on a TTY, `NO_COLOR` unset (<https://no-color.org>).
    fn is_color_terminal(&self) -> bool {
        use std::io::IsTerminal;
        let tty = match self {
            Self::Stdout => std::io::stdout().is_terminal(),
            Self::Stderr => std::io::stderr().is_terminal(),
            Self::File(_) | Self::Writer(_) => false,
        };
        tty && std::env::var_os("NO_COLOR").is_none()
    }
}

/// The channels a handler accepts (Monolog's `channels: ['mailer']` and
/// `channels: ['!event']`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Channels {
    #[default]
    All,
    Only(Vec<String>),
    Except(Vec<String>),
}

impl Channels {
    pub fn only<I: IntoIterator<Item = S>, S: Into<String>>(channels: I) -> Self {
        Self::Only(channels.into_iter().map(Into::into).collect())
    }

    pub fn except<I: IntoIterator<Item = S>, S: Into<String>>(channels: I) -> Self {
        Self::Except(channels.into_iter().map(Into::into).collect())
    }

    fn accepts(&self, channel: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(only) => only.iter().any(|c| c == channel),
            Self::Except(except) => !except.iter().any(|c| c == channel),
        }
    }
}

/// One handler: where records go, from which level and channels, in which
/// format.
pub struct Handler {
    kind: Kind,
    level: Level,
    channels: Channels,
    formatter: Formatter,
}

enum Kind {
    Stream(Stream),
    RotatingFile { path: PathBuf, max_files: usize },
    FingersCrossed(FingersCrossed),
}

impl Handler {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            level: Level::TRACE,
            channels: Channels::All,
            formatter: Formatter::Line,
        }
    }

    /// `type: stream`: every record to `stream`.
    pub fn stream(stream: Stream) -> Self {
        Self::new(Kind::Stream(stream))
    }

    /// `type: rotating_file`: `var/log/prod.log` writes to
    /// `var/log/prod-YYYY-MM-DD.log`, the date (UTC) coming from the
    /// record's timestamp, so from the clock. Opening a new day's file
    /// deletes the oldest dated files beyond `max_files` (`0` keeps them
    /// all).
    pub fn rotating_file(path: impl Into<PathBuf>, max_files: usize) -> Self {
        Self::new(Kind::RotatingFile {
            path: path.into(),
            max_files,
        })
    }

    /// `type: fingers_crossed`.
    pub fn fingers_crossed(fingers_crossed: FingersCrossed) -> Self {
        Self::new(Kind::FingersCrossed(fingers_crossed))
    }

    /// The lowest level handled; every level by default.
    pub fn level(mut self, level: Level) -> Self {
        self.level = level;
        self
    }

    pub fn channels(mut self, channels: Channels) -> Self {
        self.channels = channels;
        self
    }

    /// [`Formatter::Line`] by default; a `fingers_crossed` handler writes
    /// through its nested handler's.
    pub fn formatter(mut self, formatter: Formatter) -> Self {
        self.formatter = formatter;
        self
    }
}

/// Settings of a `fingers_crossed` handler: it keeps the records of each
/// request and passes them to its nested handler only once one reaches
/// `action_level`; from then on, the rest of that request passes through.
/// A request that ends without reaching it writes nothing. Outside any
/// request, records are kept for the whole process.
pub struct FingersCrossed {
    action_level: Level,
    excluded_http_codes: Vec<u16>,
    buffer_size: usize,
    handler: Box<Handler>,
}

impl FingersCrossed {
    pub fn new(action_level: Level, handler: Handler) -> Self {
        Self {
            action_level,
            excluded_http_codes: Vec::new(),
            buffer_size: 0,
            handler: Box::new(handler),
        }
    }

    /// A record whose `status` field is one of `codes` (a 404 logged as an
    /// error) does not trigger the handler.
    pub fn excluded_http_codes(mut self, codes: impl IntoIterator<Item = u16>) -> Self {
        self.excluded_http_codes = codes.into_iter().collect();
        self
    }

    /// Keeps only the last `size` records of a request; `0`, the default,
    /// keeps them all.
    pub fn buffer_size(mut self, size: usize) -> Self {
        self.buffer_size = size;
        self
    }
}

/// The handlers and processors of the application (Symfony's
/// `monolog:` configuration).
#[derive(Default)]
pub struct Monolog {
    handlers: Vec<Handler>,
    processors: Vec<Box<dyn Processor>>,
}

impl Monolog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a handler; every handler sees every record it accepts.
    pub fn handler(mut self, handler: Handler) -> Self {
        self.handlers.push(handler);
        self
    }

    /// Adds a processor; processors run in the order they are added.
    pub fn processor(mut self, processor: impl Processor) -> Self {
        self.processors.push(Box::new(processor));
        self
    }

    /// The `dev` recipe of `symfony/monolog-bundle`: readable lines of
    /// every level to `stream`, the `event` channel excluded. On a
    /// terminal (stdout or stderr) they are in Symfony's console colors
    /// ([`Formatter::Console`]), unless `NO_COLOR` is set.
    pub fn dev(stream: Stream) -> Self {
        let formatter = if stream.is_color_terminal() {
            Formatter::Console
        } else {
            Formatter::Line
        };
        Self::new().handler(
            Handler::stream(stream)
                .level(Level::DEBUG)
                .channels(Channels::except(["event"]))
                .formatter(formatter),
        )
    }

    /// The `test` recipe: readable lines to `stream`, only for requests
    /// that log an error (404 and 405 excepted), the `event` channel
    /// excluded.
    pub fn test(stream: Stream) -> Self {
        Self::new().handler(
            Handler::fingers_crossed(
                FingersCrossed::new(Level::ERROR, Handler::stream(stream).level(Level::DEBUG))
                    .excluded_http_codes([404, 405]),
            )
            .channels(Channels::except(["event"])),
        )
    }

    /// The `prod` recipe: JSON lines to `stream`, only for requests that
    /// log an error (404 and 405 excepted), with their last 50 records.
    pub fn prod(stream: Stream) -> Self {
        Self::new().handler(Handler::fingers_crossed(
            FingersCrossed::new(
                Level::ERROR,
                Handler::stream(stream)
                    .level(Level::DEBUG)
                    .formatter(Formatter::Json),
            )
            .excluded_http_codes([404, 405])
            .buffer_size(50),
        ))
    }

    /// Opens the outputs and returns the layer to add to the application's
    /// registry, filtered by `filter` (see [`filter`](crate::filter)) and
    /// timestamped by `clock`, with the guard that flushes the outputs
    /// when dropped (see [`non_blocking`](crate::non_blocking)): keep it
    /// until the process ends.
    ///
    /// Stdout, stderr and files are written through a non-blocking queue;
    /// a [`Stream::Writer`] is written on the thread that logs.
    pub fn layer<S>(
        self,
        filter: EnvFilter,
        clock: Arc<dyn Clock>,
    ) -> Result<(Box<dyn Layer<S> + Send + Sync>, LogGuard), LogError>
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        let mut guards = Vec::new();
        let mut slots = 0;
        let handlers = self
            .handlers
            .into_iter()
            .map(|handler| Built::new(handler, &mut guards, &mut slots))
            .collect::<Result<_, _>>()?;
        let layer = MonologLayer {
            handlers,
            processors: self.processors,
            clock,
            slots,
            outside: Mutex::new(State::default()),
        };
        Ok((
            layer.with_filter(RequestAware(filter)).boxed(),
            LogGuard { _guards: guards },
        ))
    }
}

/// Flushes the non-blocking outputs of a [`Monolog`] when dropped.
#[must_use = "dropping the guard stops the log outputs"]
pub struct LogGuard {
    _guards: Vec<WorkerGuard>,
}

/// A handler with its outputs open.
struct Built {
    level: Level,
    channels: Channels,
    kind: BuiltKind,
}

enum BuiltKind {
    Write {
        formatter: Formatter,
        output: Output,
    },
    FingersCrossed {
        /// Index of this handler's buffer in [`State::buffers`].
        slot: usize,
        action_level: Level,
        excluded_http_codes: Vec<u16>,
        buffer_size: usize,
        handler: Box<Built>,
    },
}

enum Output {
    Queue(NonBlocking),
    /// A [`RotatingFile`] behind the queue: each message is `<date>\n<line>`.
    Rotating(NonBlocking),
    Direct(Mutex<Box<dyn Write + Send>>),
}

impl Built {
    fn new(
        handler: Handler,
        guards: &mut Vec<WorkerGuard>,
        slots: &mut usize,
    ) -> Result<Self, LogError> {
        let mut queue = |sink: Box<dyn Write + Send>| {
            let (writer, guard) = tracing_appender::non_blocking(sink);
            guards.push(guard);
            writer
        };
        let output = |output| BuiltKind::Write {
            formatter: handler.formatter,
            output,
        };
        let kind = match handler.kind {
            Kind::Stream(Stream::Stdout) => output(Output::Queue(queue(Box::new(io::stdout())))),
            Kind::Stream(Stream::Stderr) => output(Output::Queue(queue(Box::new(io::stderr())))),
            Kind::Stream(Stream::File(path)) => {
                let failed = |source| LogError::File {
                    path: path.clone(),
                    source,
                };
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir).map_err(failed)?;
                }
                let file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .map_err(failed)?;
                output(Output::Queue(queue(Box::new(file))))
            }
            Kind::Stream(Stream::Writer(writer)) => output(Output::Direct(Mutex::new(writer))),
            Kind::RotatingFile { path, max_files } => {
                let file = RotatingFile::new(&path, max_files)?;
                output(Output::Rotating(queue(Box::new(file))))
            }
            Kind::FingersCrossed(settings) => {
                let slot = *slots;
                *slots += 1;
                BuiltKind::FingersCrossed {
                    slot,
                    action_level: settings.action_level,
                    excluded_http_codes: settings.excluded_http_codes,
                    buffer_size: settings.buffer_size,
                    handler: Box::new(Built::new(*settings.handler, guards, slots)?),
                }
            }
        };
        Ok(Self {
            level: handler.level,
            channels: handler.channels,
            kind,
        })
    }

    fn handle(&self, record: &Record, buffers: &mut [Buffer]) {
        // `tracing` orders levels by verbosity: ERROR < WARN < ... < TRACE.
        if record.level > self.level || !self.channels.accepts(&record.channel) {
            return;
        }
        match &self.kind {
            BuiltKind::Write { formatter, output } => output.write(record, *formatter),
            BuiltKind::FingersCrossed {
                slot,
                action_level,
                excluded_http_codes,
                buffer_size,
                handler,
            } => {
                if buffers[*slot].active {
                    handler.handle(record, buffers);
                    return;
                }
                let excluded = record
                    .field(STATUS_FIELD)
                    .and_then(Value::as_u64)
                    .is_some_and(|status| {
                        excluded_http_codes
                            .iter()
                            .any(|&code| u64::from(code) == status)
                    });
                if record.level <= *action_level && !excluded {
                    buffers[*slot].active = true;
                    for kept in std::mem::take(&mut buffers[*slot].records) {
                        handler.handle(&kept, buffers);
                    }
                    handler.handle(record, buffers);
                } else {
                    let buffer = &mut buffers[*slot].records;
                    buffer.push_back(record.clone());
                    if *buffer_size > 0 && buffer.len() > *buffer_size {
                        buffer.pop_front();
                    }
                }
            }
        }
    }
}

impl Output {
    fn write(&self, record: &Record, formatter: Formatter) {
        let mut line = formatter.format(record);
        line.push('\n');
        // A failing log sink must not take the application down.
        let _ = match self {
            Self::Queue(writer) => writer.clone().write_all(line.as_bytes()),
            Self::Rotating(writer) => {
                let timestamp = rfc3339(record.timestamp);
                let date = timestamp.split_once('T').map_or("", |(date, _)| date);
                writer
                    .clone()
                    .write_all(format!("{date}\n{line}").as_bytes())
            }
            Self::Direct(writer) => writer
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .write_all(line.as_bytes()),
        };
    }
}

/// What the handlers and processors keep for one request, or for the
/// process outside any request.
#[derive(Default)]
struct State {
    extensions: Extensions,
    buffers: Vec<Buffer>,
}

/// The records a `fingers_crossed` handler keeps.
#[derive(Default)]
struct Buffer {
    records: VecDeque<Record>,
    /// The action level was reached: records pass through.
    active: bool,
}

struct MonologLayer {
    handlers: Vec<Built>,
    processors: Vec<Box<dyn Processor>>,
    clock: Arc<dyn Clock>,
    /// Number of `fingers_crossed` handlers, nested ones included.
    slots: usize,
    /// The state outside any request.
    outside: Mutex<State>,
}

impl MonologLayer {
    fn handle(&self, mut record: Record, state: &mut State) {
        for processor in &self.processors {
            processor.process(&mut record, &mut state.extensions);
        }
        if state.buffers.len() < self.slots {
            state.buffers.resize_with(self.slots, Buffer::default);
        }
        for handler in &self.handlers {
            handler.handle(&record, &mut state.buffers);
        }
    }
}

impl<S> Layer<S> for MonologLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let timestamp = self.clock.now();
        let mut fields = Fields::default();
        event.record(&mut fields);
        let mut channel = DEFAULT_CHANNEL.to_owned();
        fields.0.retain(|(name, value)| {
            if *name != "channel" {
                return true;
            }
            channel = match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            false
        });
        let metadata = event.metadata();
        let record = Record {
            timestamp,
            level: *metadata.level(),
            channel,
            target: metadata.target(),
            fields: fields.0,
            extra: Map::new(),
        };
        // The request is the nearest request span; its state is dropped
        // with it, which resets the buffers between requests.
        match ctx
            .event_scope(event)
            .and_then(|mut scope| scope.find(|span| is_request(span.metadata())))
        {
            Some(request) => {
                let mut extensions = request.extensions_mut();
                if extensions.get_mut::<State>().is_none() {
                    extensions.insert(State::default());
                }
                let state = extensions.get_mut::<State>().expect("inserted above");
                self.handle(record, state);
            }
            None => {
                let mut state = self.outside.lock().unwrap_or_else(PoisonError::into_inner);
                self.handle(record, &mut state);
            }
        }
    }
}

/// Whether `metadata` is the one of [`request_span`](crate::request_span).
fn is_request(metadata: &Metadata<'_>) -> bool {
    metadata.is_span()
        && metadata.name() == REQUEST_SPAN_NAME
        && metadata.target() == REQUEST_SPAN_TARGET
}

/// The user's filter (`LOG_LEVEL`), except that request spans are always
/// enabled: the per-request state lives on them, so it must not depend on
/// the level.
struct RequestAware(EnvFilter);

impl<S> Filter<S> for RequestAware
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    // Every hook reaches the inner filter first, request spans included:
    // its span directives (`[request]=debug`) are registered and tracked
    // there. Only then is the request span forced on.
    fn enabled(&self, metadata: &Metadata<'_>, ctx: &Context<'_, S>) -> bool {
        Filter::<S>::enabled(&self.0, metadata, ctx) || is_request(metadata)
    }

    fn callsite_enabled(&self, metadata: &'static Metadata<'static>) -> Interest {
        let interest = Filter::<S>::callsite_enabled(&self.0, metadata);
        if is_request(metadata) {
            Interest::always()
        } else {
            interest
        }
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        let request = LevelFilter::from_level(crate::REQUEST_SPAN_LEVEL);
        Filter::<S>::max_level_hint(&self.0).map(|hint| hint.max(request))
    }

    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        Filter::<S>::on_new_span(&self.0, attrs, id, ctx);
    }

    fn on_record(&self, id: &Id, values: &SpanValues<'_>, ctx: Context<'_, S>) {
        Filter::<S>::on_record(&self.0, id, values, ctx);
    }

    fn on_enter(&self, id: &Id, ctx: Context<'_, S>) {
        Filter::<S>::on_enter(&self.0, id, ctx);
    }

    fn on_exit(&self, id: &Id, ctx: Context<'_, S>) {
        Filter::<S>::on_exit(&self.0, id, ctx);
    }

    fn on_close(&self, id: Id, ctx: Context<'_, S>) {
        Filter::<S>::on_close(&self.0, id, ctx);
    }
}
