//! OpenTelemetry tracing setup and automatic spans (US-11.1, DEV-SFR-63).
//!
//! - [`http`]: a tower-http `TraceLayer` that opens one server span per
//!   request with the OpenTelemetry HTTP semantic attributes and continues
//!   the caller's trace from its `traceparent` header.
//! - [`sql`]: a span for one SQL statement that records the statement text
//!   and never the bound parameter values.
//! - [`propagation`]: W3C Trace Context inject and extract, so a message
//!   dispatched while handling a request carries the request's trace.
//!
//! Spans are plain `tracing` spans. They reach OpenTelemetry through the
//! `tracing-opentelemetry` layer installed in the subscriber.

pub mod http;
pub mod propagation;
pub mod sql;
