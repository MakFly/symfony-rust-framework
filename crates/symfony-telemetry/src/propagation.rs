//! W3C Trace Context (`traceparent`, `tracestate`) inject and extract.
//!
//! A message dispatched while handling a request carries the request's
//! trace: inject the current span's context into the message headers with
//! [`inject_current`], and continue it on the consumer side with
//! [`extract`]. Any `HashMap<String, String>` is a carrier.

use std::str::FromStr;

use http::HeaderMap;
use opentelemetry::Context;
use opentelemetry::propagation::{Extractor, Injector};
use opentelemetry::trace::{SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState};
use tracing_opentelemetry::OpenTelemetrySpanExt;

const TRACEPARENT: &str = "traceparent";
const TRACESTATE: &str = "tracestate";

/// Reads the remote span context from `carrier`. Returns an empty context
/// when `traceparent` is missing or malformed.
pub fn extract(carrier: &dyn Extractor) -> Context {
    match carrier.get(TRACEPARENT).and_then(parse_traceparent) {
        Some((trace_id, span_id, flags)) => {
            // Several `tracestate` header lines form one list.
            let state = carrier
                .get_all(TRACESTATE)
                .and_then(|values| TraceState::from_str(&values.join(",")).ok())
                .unwrap_or_default();
            let remote = SpanContext::new(trace_id, span_id, flags, true, state);
            Context::new().with_remote_span_context(remote)
        }
        None => Context::new(),
    }
}

/// Writes `cx`'s span context into `carrier`. Writes nothing when `cx`
/// has no valid span context. `tracestate` is always written, empty when
/// `cx` has none, so a reused carrier never keeps a previous trace's state.
pub fn inject(cx: &Context, carrier: &mut dyn Injector) {
    let span = cx.span();
    let sc = span.span_context();
    if !sc.is_valid() {
        return;
    }
    carrier.set(
        TRACEPARENT,
        format!(
            "00-{}-{}-{:02x}",
            sc.trace_id(),
            sc.span_id(),
            sc.trace_flags().to_u8()
        ),
    );
    carrier.set(TRACESTATE, sc.trace_state().header());
}

/// Writes the context of the current `tracing` span into `carrier`.
pub fn inject_current(carrier: &mut dyn Injector) {
    inject(&tracing::Span::current().context(), carrier);
}

/// Reads trace headers from an HTTP header map.
pub struct HeaderExtractor<'a>(pub &'a HeaderMap);

impl Extractor for HeaderExtractor<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(|value| value.to_str().ok())
    }

    fn get_all(&self, key: &str) -> Option<Vec<&str>> {
        let values: Vec<&str> = self
            .0
            .get_all(key)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect();
        (!values.is_empty()).then_some(values)
    }

    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(|name| name.as_str()).collect()
    }
}

/// Parses `version-traceid-spanid-flags` per the W3C Trace Context spec.
fn parse_traceparent(value: &str) -> Option<(TraceId, SpanId, TraceFlags)> {
    let parts: Vec<&str> = value.trim().split('-').collect();
    let [version, trace_id, span_id, flags, rest @ ..] = parts.as_slice() else {
        return None;
    };
    let lower_hex = |s: &str, len: usize| {
        s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    // Version ff is invalid; version 00 has exactly four fields.
    if !lower_hex(version, 2) || *version == "ff" || (*version == "00" && !rest.is_empty()) {
        return None;
    }
    if !lower_hex(trace_id, 32) || !lower_hex(span_id, 16) || !lower_hex(flags, 2) {
        return None;
    }
    let trace_id = TraceId::from_hex(trace_id).ok()?;
    let span_id = SpanId::from_hex(span_id).ok()?;
    if trace_id == TraceId::INVALID || span_id == SpanId::INVALID {
        return None;
    }
    let flags = u8::from_str_radix(flags, 16).ok()? & TraceFlags::SAMPLED.to_u8();
    Some((trace_id, span_id, TraceFlags::new(flags)))
}
