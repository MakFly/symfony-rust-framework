//! Span for one SQL statement.
//!
//! The span records the statement text as written, with its placeholders
//! (`$1`, `?`). The signature takes no parameter values, so they cannot
//! reach the trace. Callers pass the parameterized statement, never one
//! with literal values inlined.

use std::future::Future;

use tracing::instrument::Instrumented;
use tracing::{Instrument, Span};

/// Opens a client span for `statement` sent to `system`, the OpenTelemetry
/// `db.system.name` value (`"postgresql"`, `"sqlite"`).
///
/// Attributes: `db.system.name`, `db.query.text`, `db.operation.name`
/// (the first keyword after any leading comments, uppercased).
pub fn sql_span(system: &'static str, statement: &str) -> Span {
    let operation = first_keyword(statement).to_ascii_uppercase();
    tracing::info_span!(
        "sql",
        otel.name = %operation,
        otel.kind = "client",
        db.system.name = system,
        db.operation.name = %operation,
        db.query.text = statement,
    )
}

/// Runs `run(params)` inside [`sql_span`]: the driver call that binds
/// `params` to `statement`. The span sees the statement, not `params`.
pub fn trace_query<P, F, Fut>(
    system: &'static str,
    statement: &str,
    params: P,
    run: F,
) -> Instrumented<Fut>
where
    F: FnOnce(P) -> Fut,
    Fut: Future,
{
    run(params).instrument(sql_span(system, statement))
}

/// First word of `statement` after leading `/* */` and `--` comments.
fn first_keyword(statement: &str) -> &str {
    let mut rest = statement.trim_start();
    loop {
        if let Some(after) = rest.strip_prefix("/*") {
            rest = after.split_once("*/").map_or("", |(_, tail)| tail);
        } else if let Some(after) = rest.strip_prefix("--") {
            rest = after.split_once('\n').map_or("", |(_, tail)| tail);
        } else {
            break;
        }
        rest = rest.trim_start();
    }
    rest.split_whitespace().next().unwrap_or_default()
}
