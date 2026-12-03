//! Span for one SQL statement.
//!
//! The span records the statement text as written, with its placeholders
//! (`$1`, `?`). The signature takes no parameter values, so they cannot
//! reach the trace. Callers pass the parameterized statement, never one
//! with literal values inlined.

use tracing::Span;

/// Opens a client span for `statement` sent to `system`, the OpenTelemetry
/// `db.system.name` value (`"postgresql"`, `"sqlite"`).
///
/// Attributes: `db.system.name`, `db.query.text`, `db.operation.name`
/// (the first keyword, uppercased). Run the query inside the span with
/// `tracing::Instrument::instrument`.
pub fn sql_span(system: &'static str, statement: &str) -> Span {
    let operation = statement
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    tracing::info_span!(
        "sql",
        otel.name = %operation,
        otel.kind = "client",
        db.system.name = system,
        db.operation.name = %operation,
        db.query.text = statement,
    )
}
