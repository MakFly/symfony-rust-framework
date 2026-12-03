//! Acceptance tests of US-11.2 (DEV-SFR-64).

use std::env::VarError;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use opentelemetry::Context;
use opentelemetry::trace::{SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState};
use serde_json::Value;
use symfony_clock::{MockClock, Modify, NativeClock};
use symfony_log::{LEVEL_VAR, LogError, LogFormat, filter, layer};
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::Registry;

/// In-memory log output shared between the subscriber and the test.
#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl Buffer {
    fn lines(&self) -> Vec<String> {
        let bytes = self.0.lock().unwrap().clone();
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

impl io::Write for Buffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Buffer {
    type Writer = Buffer;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

const TRACE_A: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const TRACE_B: &str = "0af7651916cd43dd8448eb211c80319c";

/// Runs `body` under a registry with the OpenTelemetry layer and the log
/// layer at `level`, and returns the log lines.
fn run(format: LogFormat, level: &str, body: impl FnOnce()) -> Vec<String> {
    let buffer = Buffer::default();
    let level = level.to_owned();
    let subscriber = Registry::default()
        .with(tracing_opentelemetry::layer())
        .with(layer(
            format,
            filter(|_| Ok(level)).unwrap(),
            buffer.clone(),
            Arc::new(NativeClock),
        ));
    tracing::subscriber::with_default(subscriber, body);
    buffer.lines()
}

/// The context of the remote trace `trace_id` (an incoming `traceparent`).
fn remote(trace_id: &str) -> Context {
    Context::new().with_remote_span_context(SpanContext::new(
        TraceId::from_hex(trace_id).unwrap(),
        SpanId::from_hex("00f067aa0ba902b7").unwrap(),
        TraceFlags::SAMPLED,
        true,
        TraceState::default(),
    ))
}

/// A span whose parent is the remote trace `trace_id`.
fn request_span(trace_id: &str) -> Span {
    let span = tracing::info_span!("request", password = "hunter2");
    span.set_parent(remote(trace_id)).unwrap();
    span
}

/// One event outside any span, then two inside a request span of `TRACE_A`.
fn capture(format: LogFormat, level: &str) -> Vec<String> {
    run(format, level, || {
        tracing::info!("outside any span");
        let _entered = request_span(TRACE_A).entered();
        tracing::info!(user = 42, "inside the request");
        tracing::debug!("debug detail");
    })
}

fn parse(lines: &[String]) -> Vec<Value> {
    lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn every_json_line_carries_the_trace_id() {
    let lines = capture(LogFormat::Json, "info");
    let events = parse(&lines);

    assert_eq!(events.len(), 2, "{lines:?}");
    assert_eq!(events[0].get("trace_id"), Some(&Value::Null));
    assert_eq!(events[0]["message"], "outside any span");
    assert_eq!(events[1]["trace_id"], TRACE_A);
    assert_eq!(events[1]["message"], "inside the request");
    assert_eq!(events[1]["user"], 42);
    assert_eq!(events[1]["level"], "INFO");
}

#[test]
fn every_text_line_carries_the_trace_id() {
    let lines = capture(LogFormat::Text, "info");

    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].starts_with("trace_id=- "), "{}", lines[0]);
    assert!(lines[0].contains("outside any span"), "{}", lines[0]);
    assert!(
        lines[1].starts_with(&format!("trace_id={TRACE_A} ")),
        "{}",
        lines[1]
    );
    assert!(lines[1].contains("inside the request"), "{}", lines[1]);
}

#[test]
fn level_comes_from_the_environment_variable() {
    let mut asked = None;
    let parsed = filter(|name| {
        asked = Some(name);
        Ok("debug".to_owned())
    });
    assert!(parsed.is_ok());
    assert_eq!(asked, Some(LEVEL_VAR));
    assert_eq!(LEVEL_VAR, "LOG_LEVEL");

    let messages = |level| -> Vec<Value> {
        parse(&capture(LogFormat::Json, level))
            .into_iter()
            .map(|event| event["message"].clone())
            .collect()
    };
    assert_eq!(
        messages("debug"),
        ["outside any span", "inside the request", "debug detail"]
    );
    assert_eq!(messages("info"), ["outside any span", "inside the request"]);
    assert!(messages("warn").is_empty());
}

#[test]
fn unset_level_defaults_to_info_and_invalid_level_is_rejected() {
    let unset = filter(|_| Err(VarError::NotPresent)).unwrap();
    assert_eq!(unset.to_string(), "info");

    let error = filter(|_| Ok("info,app=loud".to_owned())).unwrap_err();
    assert!(matches!(error, LogError::InvalidFilter));
}

#[test]
fn filter_accepts_std_env_var() {
    // The documented call: it must compile. The process value is not asserted.
    let _ = filter(std::env::var);
}

#[test]
fn invalid_level_error_does_not_echo_the_value() {
    let secret = "app=postgres://user:hunter2@db/app";
    let error = filter(|_| Ok(secret.to_owned())).unwrap_err();

    for shown in [error.to_string(), format!("{error:?}")] {
        assert!(!shown.contains("hunter2"), "{shown}");
    }
}

#[test]
fn event_field_named_like_a_reserved_key_does_not_shadow_it() {
    let lines = run(LogFormat::Json, "info", || {
        let _entered = request_span(TRACE_A).entered();
        tracing::info!(
            trace_id = "forged",
            level = "x",
            "event with clashing fields"
        );
    });

    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].matches("\"trace_id\"").count(), 1, "{}", lines[0]);
    assert_eq!(lines[0].matches("\"level\"").count(), 1, "{}", lines[0]);
    let event = &parse(&lines)[0];
    assert_eq!(event["trace_id"], TRACE_A);
    assert_eq!(event["level"], "INFO");
    assert_eq!(event["field.trace_id"], "forged");
    assert_eq!(event["field.level"], "x");
}

#[test]
fn explicit_parent_span_gives_the_trace_id() {
    let lines = run(LogFormat::Json, "info", || {
        let span_b = request_span(TRACE_B);
        let _entered = request_span(TRACE_A).entered();
        tracing::info!(parent: &span_b, "event of request B");
        tracing::info!(parent: None, "explicit root event");
    });
    let events = parse(&lines);

    assert_eq!(events.len(), 2, "{lines:?}");
    assert_eq!(events[0]["trace_id"], TRACE_B);
    assert_eq!(events[1].get("trace_id"), Some(&Value::Null));
}

#[test]
fn span_fields_are_not_written() {
    for format in [LogFormat::Json, LogFormat::Text] {
        let lines = capture(format, "info");
        assert_eq!(lines.len(), 2, "{lines:?}");
        for line in &lines {
            assert!(!line.contains("hunter2"), "{line}");
            assert!(!line.contains("password"), "{line}");
        }
    }
}

#[test]
fn multiline_text_event_stays_on_one_line() {
    let lines = run(LogFormat::Text, "info", || {
        let _entered = request_span(TRACE_A).entered();
        tracing::info!(detail = "a\nb", "first line\nsecond line\r\nthird line");
    });

    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with(&format!("trace_id={TRACE_A} ")),
        "{}",
        lines[0]
    );
    assert!(
        lines[0].contains("first line\\nsecond line\\r\\nthird line"),
        "{}",
        lines[0]
    );
}

#[test]
fn warn_inside_an_info_span_keeps_the_trace_id_under_a_warn_filter() {
    let lines = run(LogFormat::Json, "warn", || {
        let _entered = request_span(TRACE_A).entered();
        tracing::warn!("slow request");
    });
    let events = parse(&lines);

    assert_eq!(events.len(), 1, "{lines:?}");
    assert_eq!(events[0]["trace_id"], TRACE_A);
}

#[test]
fn context_attached_without_a_span_gives_the_trace_id() {
    let lines = run(LogFormat::Json, "info", || {
        let _guard = remote(TRACE_B).attach();
        tracing::info!("before any span");
    });
    let events = parse(&lines);

    assert_eq!(events.len(), 1, "{lines:?}");
    assert_eq!(events[0]["trace_id"], TRACE_B);
}

#[test]
fn text_line_escapes_terminal_control_sequences() {
    let lines = run(LogFormat::Text, "info", || {
        tracing::info!(agent = "x\x1b[8m", "hidden \x1b[2Jtext\tend");
    });

    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(!lines[0].contains('\x1b'), "{:?}", lines[0]);
    assert!(
        lines[0].contains("hidden \\u{1b}[2Jtext\\tend"),
        "{}",
        lines[0]
    );
    assert!(lines[0].contains(r#"agent="x\u001b[8m""#), "{}", lines[0]);
}

#[test]
fn fields_named_level_and_field_level_keep_both_values() {
    let lines = run(LogFormat::Json, "info", || {
        tracing::info!(level = "a", field.level = "b", "clash");
    });
    let event = &parse(&lines)[0];

    assert_eq!(event["level"], "INFO");
    assert_eq!(event["field.level"], "a");
    assert_eq!(event["field.field.level"], "b");
}

#[test]
fn error_field_keeps_its_source_chain() {
    #[derive(Debug)]
    struct Refused;
    impl std::fmt::Display for Refused {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("connection refused")
        }
    }
    impl std::error::Error for Refused {}

    #[derive(Debug)]
    struct Connect(Refused);
    impl std::fmt::Display for Connect {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("cannot reach the database")
        }
    }
    impl std::error::Error for Connect {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    let error = Connect(Refused);
    let lines = run(LogFormat::Json, "info", || {
        tracing::error!(error = &error as &dyn std::error::Error, "startup failed");
    });
    let event = &parse(&lines)[0];

    assert_eq!(
        event["error"],
        "cannot reach the database: connection refused"
    );
}

#[test]
fn explicit_parent_under_a_scoped_arc_subscriber_logs_null_not_another_trace() {
    // Documented limit: a scoped `Arc` subscriber hides the dispatch the
    // explicit parent needs. The line must say "no trace", never TRACE_A.
    let buffer = Buffer::default();
    let subscriber = Registry::default()
        .with(tracing_opentelemetry::layer())
        .with(layer(
            LogFormat::Json,
            filter(|_| Ok("info".to_owned())).unwrap(),
            buffer.clone(),
            Arc::new(NativeClock),
        ));
    tracing::subscriber::with_default(Arc::new(subscriber), || {
        let span_b = request_span(TRACE_B);
        let _entered = request_span(TRACE_A).entered();
        tracing::info!("contextual event");
        tracing::info!(parent: &span_b, "explicit parent event");
    });
    let lines = buffer.lines();
    let events = parse(&lines);

    assert_eq!(events.len(), 2, "{lines:?}");
    assert_eq!(events[0]["trace_id"], TRACE_A);
    assert_eq!(events[1].get("trace_id"), Some(&Value::Null));
}

#[test]
fn timestamp_comes_from_the_clock() {
    let buffer = Buffer::default();
    let clock = Arc::new(MockClock::new(
        UNIX_EPOCH + Duration::from_micros(1_700_000_000_123_456),
    ));
    let subscriber = Registry::default().with(layer(
        LogFormat::Json,
        filter(|_| Ok("info".to_owned())).unwrap(),
        buffer.clone(),
        clock.clone(),
    ));
    tracing::subscriber::with_default(subscriber, || {
        tracing::info!("first");
        clock.modify(Modify::Add(Duration::from_secs(86_400)));
        tracing::info!("second");
    });
    let lines = buffer.lines();
    let events = parse(&lines);
    assert_eq!(events[0]["timestamp"], "2023-11-14T22:13:20.123456Z");
    assert_eq!(events[1]["timestamp"], "2023-11-15T22:13:20.123456Z");
}
