//! Acceptance tests of US-11.2 (DEV-SFR-64): level, line contents and formats.

use std::env::VarError;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::Value;
use symfony_clock::{MockClock, Modify, NativeClock};
use symfony_log::{Formatter, Handler, LEVEL_VAR, LogError, Monolog, Stream, filter};
use tracing::Span;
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

/// Runs `body` under a registry with the log layer at `level`, and returns
/// the log lines.
fn run(format: Formatter, level: &str, body: impl FnOnce()) -> Vec<String> {
    let buffer = Buffer::default();
    let level = level.to_owned();
    let (layer, _guard) = Monolog::new()
        .handler(Handler::stream(Stream::writer(buffer.clone())).formatter(format))
        .layer(filter(|_| Ok(level)).unwrap(), Arc::new(NativeClock))
        .unwrap();
    let subscriber = Registry::default().with(layer);
    tracing::subscriber::with_default(subscriber, body);
    buffer.lines()
}

/// A span with a field that must not reach the logs.
fn request_span() -> Span {
    tracing::info_span!("request", password = "hunter2")
}

/// One event outside any span, then two inside a request span.
fn capture(format: Formatter, level: &str) -> Vec<String> {
    run(format, level, || {
        tracing::info!("outside any span");
        let _entered = request_span().entered();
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
fn json_line_holds_timestamp_level_target_and_the_event_fields() {
    let lines = capture(Formatter::Json, "info");
    let events = parse(&lines);

    assert_eq!(events.len(), 2, "{lines:?}");
    assert_eq!(events[0]["message"], "outside any span");
    let event = events[1].as_object().unwrap();
    let mut keys: Vec<&str> = event.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["channel", "level", "message", "target", "timestamp", "user"]
    );
    assert_eq!(event["message"], "inside the request");
    assert_eq!(event["user"], 42);
    assert_eq!(event["level"], "INFO");
    assert_eq!(event["target"], "logs");
}

#[test]
fn text_line_starts_with_timestamp_channel_level_and_target() {
    let lines = capture(Formatter::Line, "info");

    assert_eq!(lines.len(), 2, "{lines:?}");
    for (line, message) in lines.iter().zip(["outside any span", "inside the request"]) {
        let (timestamp, rest) = line.split_once(' ').unwrap();
        assert!(timestamp.ends_with('Z'), "{line}");
        assert!(rest.starts_with("app.INFO logs: "), "{line}");
        assert!(rest.contains(message), "{line}");
    }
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
        parse(&capture(Formatter::Json, level))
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
fn unset_level_defaults_to_debug_and_invalid_level_is_rejected() {
    let unset = filter(|_| Err(VarError::NotPresent)).unwrap();
    assert_eq!(unset.to_string(), "debug");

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
    let lines = run(Formatter::Json, "info", || {
        tracing::info!(
            timestamp = "forged",
            level = "x",
            "event with clashing fields"
        );
    });

    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].matches("\"timestamp\"").count(), 1, "{}", lines[0]);
    assert_eq!(lines[0].matches("\"level\"").count(), 1, "{}", lines[0]);
    let event = &parse(&lines)[0];
    assert_ne!(event["timestamp"], "forged");
    assert_eq!(event["level"], "INFO");
    assert_eq!(event["field.timestamp"], "forged");
    assert_eq!(event["field.level"], "x");
}

#[test]
fn span_fields_are_not_written() {
    for format in [Formatter::Json, Formatter::Line] {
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
    let lines = run(Formatter::Line, "info", || {
        let _entered = request_span().entered();
        tracing::info!(detail = "a\nb", "first line\nsecond line\r\nthird line");
    });

    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("first line\\nsecond line\\r\\nthird line"),
        "{}",
        lines[0]
    );
}

#[test]
fn text_line_escapes_terminal_control_sequences() {
    let lines = run(Formatter::Line, "info", || {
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
    let lines = run(Formatter::Json, "info", || {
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
    let lines = run(Formatter::Json, "info", || {
        tracing::error!(error = &error as &dyn std::error::Error, "startup failed");
    });
    let event = &parse(&lines)[0];

    assert_eq!(
        event["error"],
        "cannot reach the database: connection refused"
    );
}

#[test]
fn timestamp_comes_from_the_clock() {
    let buffer = Buffer::default();
    let clock = Arc::new(MockClock::new(
        UNIX_EPOCH + Duration::from_micros(1_700_000_000_123_456),
    ));
    let (layer, _guard) = Monolog::new()
        .handler(Handler::stream(Stream::writer(buffer.clone())).formatter(Formatter::Json))
        .layer(filter(|_| Ok("info".to_owned())).unwrap(), clock.clone())
        .unwrap();
    let subscriber = Registry::default().with(layer);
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
