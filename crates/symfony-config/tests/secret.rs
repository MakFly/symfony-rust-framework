//! US-1.2: a `Secret<T>` never shows in `Debug`, logs or traces.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

use symfony_config::{Config, ConfigError, Environment, Secret};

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

#[test]
fn secret_is_redacted_in_logs_and_spans() {
    let config = config();
    let buffer = Buffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_span_events(tracing_subscriber::fmt::format::FmtSpan::FULL)
        .finish();

    tracing::subscriber::with_default(subscriber, || {
        let span = tracing::info_span!("boot", key = ?config.api_key, ?config);
        let _guard = span.enter();
        tracing::info!(key = ?config.api_key, ?config, "config loaded");
    });

    let output = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
    assert!(output.contains("config loaded"));
    assert!(output.contains("Secret([REDACTED])"));
    assert!(!output.contains(VALUE));
}

/// The parse error of a secret does not quote the value either.
#[test]
fn secret_parse_error_hides_the_value() {
    #[derive(Config, Debug)]
    #[allow(dead_code)]
    struct PinConfig {
        pin: Secret<u32>,
    }
    let real = HashMap::from([("PIN".to_owned(), VALUE.to_owned())]);
    let env =
        Environment::load_from(real, concat!(env!("CARGO_TARGET_TMPDIR"), "/no-dotenv")).unwrap();

    let err = env.config::<PinConfig>().unwrap_err();

    assert!(matches!(err, ConfigError::Invalid { .. }));
    assert!(!err.to_string().contains(VALUE));
}
