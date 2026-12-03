//! The trace id survives a subscriber installed as `Arc` with
//! `set_global_default`, which does not forward `on_register_dispatch`
//! (DEV-SFR-64). Own test binary: the global default is process-wide.

use std::io;
use std::sync::{Arc, Mutex};

use opentelemetry::Context;
use opentelemetry::trace::{SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState};
use serde_json::Value;
use symfony_clock::NativeClock;
use symfony_log::{LogFormat, filter, layer};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::Registry;

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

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

fn request_span(trace_id: &str) -> tracing::Span {
    let span = tracing::info_span!("request");
    span.set_parent(Context::new().with_remote_span_context(SpanContext::new(
        TraceId::from_hex(trace_id).unwrap(),
        SpanId::from_hex("00f067aa0ba902b7").unwrap(),
        TraceFlags::SAMPLED,
        true,
        TraceState::default(),
    )))
    .unwrap();
    span
}

#[test]
fn trace_id_survives_an_arc_global_subscriber() {
    const TRACE_A: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
    const TRACE_B: &str = "0af7651916cd43dd8448eb211c80319c";
    let buffer = Buffer::default();
    let subscriber = Registry::default()
        .with(tracing_opentelemetry::layer())
        .with(layer(
            LogFormat::Json,
            filter(|_| Ok("info".to_owned())).unwrap(),
            buffer.clone(),
            Arc::new(NativeClock),
        ));
    tracing::subscriber::set_global_default(Arc::new(subscriber)).unwrap();

    let span_b = request_span(TRACE_B);
    let _entered = request_span(TRACE_A).entered();
    tracing::info!("contextual event");
    tracing::info!(parent: &span_b, "explicit parent event");

    let output = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
    let events: Vec<Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 2, "{output}");
    assert_eq!(events[0]["trace_id"], TRACE_A);
    assert_eq!(events[1]["trace_id"], TRACE_B);
}
