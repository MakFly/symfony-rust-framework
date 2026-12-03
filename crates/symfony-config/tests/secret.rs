//! US-1.2: a `Secret<T>` never shows in `Debug`, logs or traces.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

use symfony_config::{Config, ConfigError, EnvValue, Environment, Secret};
use tracing_subscriber::fmt::format::FmtSpan;

const VALUE: &str = "s3cr3t-value-42";

#[derive(Config, Debug)]
struct ApiConfig {
    api_key: Secret<String>,
}

fn config() -> ApiConfig {
    let real = HashMap::from([("API_KEY".to_owned(), VALUE.to_owned())]);
    Environment::load_from(real, concat!(env!("CARGO_TARGET_TMPDIR"), "/no-dotenv"))
        .unwrap()
        .config()
        .unwrap()
}

#[test]
fn secret_is_redacted_in_debug() {
    let config = config();

    assert_eq!(config.api_key.expose(), VALUE);
    let debug = format!("{config:?} {config:#?}");
    assert!(!debug.contains(VALUE));
    assert!(debug.contains("Secret([REDACTED])"));
}

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn capture(span_events: FmtSpan, emit: impl FnOnce()) -> String {
    let buffer = Buffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_span_events(span_events)
        .finish();
    tracing::subscriber::with_default(subscriber, emit);
    String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap()
}

#[test]
fn secret_is_redacted_in_logs() {
    let config = config();

    let output = capture(FmtSpan::NONE, || {
        tracing::info!(key = ?config.api_key, ?config, "config loaded");
    });

    assert!(output.contains("config loaded key=Secret([REDACTED])"));
    assert!(!output.contains(VALUE));
}

/// Only span events are emitted here: no log line can satisfy the asserts.
#[test]
fn secret_is_redacted_in_traces() {
    let config = config();

    let output = capture(FmtSpan::NEW | FmtSpan::CLOSE, || {
        let span = tracing::info_span!("boot", key = ?config.api_key, ?config);
        drop(span.enter());
    });

    assert!(output.contains("boot{key=Secret([REDACTED])"));
    assert!(output.contains("new"));
    assert!(output.contains("close"));
    assert!(!output.contains(VALUE));
}

/// A parser whose error quotes its input: the secret's error must not.
struct Pin;

impl EnvValue for Pin {
    fn parse_env(raw: &str) -> Result<Self, String> {
        Err(format!("{raw} is not a pin"))
    }
}

#[test]
fn secret_parse_error_hides_the_value() {
    #[derive(Config)]
    #[allow(dead_code)]
    struct PinConfig {
        pin: Secret<Pin>,
    }
    let real = HashMap::from([("PIN".to_owned(), VALUE.to_owned())]);
    let env =
        Environment::load_from(real, concat!(env!("CARGO_TARGET_TMPDIR"), "/no-dotenv")).unwrap();
    assert!(Pin::parse_env(VALUE).is_err_and(|reason| reason.contains(VALUE)));

    let Err(err) = env.config::<PinConfig>() else {
        panic!("the pin must not parse");
    };

    assert!(matches!(err, ConfigError::Invalid { .. }));
    assert!(!err.to_string().contains(VALUE));
}
