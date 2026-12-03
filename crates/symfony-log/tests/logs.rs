//! Acceptance tests of US-11.2 (DEV-SFR-64).

use std::env::VarError;
use std::io;
use std::sync::{Arc, Mutex};

use opentelemetry::Context;
use opentelemetry::trace::{SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState};
use serde_json::Value;
use symfony_log::{LEVEL_VAR, LogError, LogFormat, filter, layer};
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

const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";

/// Runs `body` under a registry with the OpenTelemetry layer and the log
/// layer, inside a span whose parent is a remote trace (an incoming
/// `traceparent`), plus one event outside any span. Returns the log lines.
fn capture(format: LogFormat, level: &str) -> Vec<String> {
    let buffer = Buffer::default();
    let level = level.to_owned();
    let subscriber = Registry::default()
        .with(tracing_opentelemetry::layer())
        .with(layer(
            format,
            filter(|_| Ok(level)).unwrap(),
            buffer.clone(),
        ));
    tracing::subscriber::with_default(subscriber, || {
        tracing::info!("outside any span");
        let remote = SpanContext::new(
            TraceId::from_hex(TRACE_ID).unwrap(),
            SpanId::from_hex("00f067aa0ba902b7").unwrap(),
            TraceFlags::SAMPLED,
            true,
            TraceState::default(),
        );
        let span = tracing::info_span!("request");
        span.set_parent(Context::new().with_remote_span_context(remote))
            .unwrap();
        let _entered = span.enter();
        tracing::info!(user = 42, "inside the request");
        tracing::debug!("debug detail");
    });
    buffer.lines()
}

#[test]
fn every_json_line_carries_the_trace_id() {
    let lines = capture(LogFormat::Json, "info");
    let events: Vec<Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();

    assert_eq!(events.len(), 2, "{lines:?}");
    assert_eq!(events[0]["trace_id"], Value::Null);
    assert_eq!(events[0]["message"], "outside any span");
    assert_eq!(events[1]["trace_id"], TRACE_ID);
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
        lines[1].starts_with(&format!("trace_id={TRACE_ID} ")),
        "{}",
        lines[1]
    );
    assert!(lines[1].contains("inside the request"), "{}", lines[1]);
}

#[test]
fn level_comes_from_the_environment_variable() {
    let mut asked = None;
    let parsed = filter(|name| {
        asked = Some(name.to_owned());
        Ok("debug".to_owned())
    });
    assert!(parsed.is_ok());
    assert_eq!(asked.as_deref(), Some(LEVEL_VAR));
    assert_eq!(LEVEL_VAR, "LOG_LEVEL");

    let messages = |level| -> Vec<String> {
        capture(LogFormat::Json, level)
            .iter()
            .map(|line| {
                serde_json::from_str::<Value>(line).unwrap()["message"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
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
    assert!(matches!(error, LogError::InvalidFilter { ref value, .. } if value == "info,app=loud"));
    assert!(
        error
            .to_string()
            .starts_with("LOG_LEVEL=\"info,app=loud\" is not a valid log filter: "),
        "{error}"
    );
}
