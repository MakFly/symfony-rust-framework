//! The non-blocking writer (US-1.0, DEV-SFR-78): a stalled sink does not
//! block the thread that logs, and dropping the guard flushes the queue.

use std::io;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use symfony_clock::{Clock, NativeClock};
use symfony_log::{Formatter, Handler, Monolog, Stream, filter, non_blocking};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::Registry;

/// Runs `body` under the log layer writing to `writer`.
fn with_log_layer(writer: impl io::Write + Send + 'static, body: impl FnOnce()) {
    let (layer, _guard) = Monolog::new()
        .handler(Handler::stream(Stream::writer(writer)).formatter(Formatter::Json))
        .layer(
            filter(|_| Ok("info".to_owned())).unwrap(),
            Arc::new(NativeClock),
        )
        .unwrap();
    let subscriber = Registry::default().with(layer);
    tracing::subscriber::with_default(subscriber, body);
}

/// A sink whose first write waits until the test releases it, like a pipe
/// nobody reads. It gives up after 30 s and then writes at once, so a
/// regression fails on the elapsed time instead of hanging.
struct StalledSink(Option<Receiver<()>>);

impl io::Write for StalledSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(release) = self.0.take() {
            let _ = release.recv_timeout(Duration::from_secs(30));
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn stalled_sink_does_not_block_the_logging_thread() {
    let (release, stalled): (Sender<()>, _) = channel();
    let (writer, guard) = non_blocking(StalledSink(Some(stalled)));
    let clock = NativeClock;
    let start = clock.now();
    // More lines than the queue holds: the extra ones are dropped.
    with_log_layer(writer, || {
        for line in 0..130_000 {
            tracing::info!(line, "request handled");
        }
    });
    let elapsed = clock.now().duration_since(start).unwrap_or_default();
    // Unblock the writer thread before the guard waits for it.
    drop(release);
    drop(guard);
    assert!(
        elapsed < Duration::from_secs(20),
        "logging took {elapsed:?}"
    );
}

/// A sink that keeps what it receives.
#[derive(Clone, Default)]
struct Kept(Arc<Mutex<Vec<u8>>>);

impl io::Write for Kept {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn dropping_the_guard_writes_the_last_line() {
    let kept = Kept::default();
    let (writer, guard) = non_blocking(kept.clone());
    with_log_layer(writer, || tracing::info!("last line before exit"));
    drop(guard);
    let written = String::from_utf8(kept.0.lock().unwrap().clone()).unwrap();
    assert!(written.contains("last line before exit"), "{written:?}");
}
