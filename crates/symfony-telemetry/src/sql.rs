//! Span for one SQL statement.
//!
//! The span records the statement text as written, with its placeholders
//! (`$1`, `?`). The signature takes no parameter values, so they cannot
//! reach the trace. Callers pass the parameterized statement, never one
//! with literal values inlined.

use std::future::Future;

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
/// `params` to `statement`, both its synchronous part and its future. The
/// span sees the statement, not `params`. The returned future is opaque,
/// so `Debug` cannot print the values it holds. It does not borrow
/// `statement` (`use<..>` leaves its lifetime out).
pub fn trace_query<P, F, Fut>(
    system: &'static str,
    statement: &str,
    params: P,
    run: F,
) -> impl Future<Output = Fut::Output> + use<P, F, Fut>
where
    F: FnOnce(P) -> Fut,
    Fut: Future,
{
    let span = sql_span(system, statement);
    span.in_scope(|| run(params)).instrument(span)
}

/// First word of `statement` after leading `/* */` comments (nested, as
/// PostgreSQL allows) and `--` comments.
fn first_keyword(statement: &str) -> &str {
    let mut rest = statement.trim_start();
    loop {
        if rest.starts_with("/*") {
            rest = skip_block_comment(rest);
        } else if let Some(after) = rest.strip_prefix("--") {
            rest = after.split_once('\n').map_or("", |(_, tail)| tail);
        } else {
            break;
        }
        rest = rest.trim_start();
    }
    rest.split_whitespace().next().unwrap_or_default()
}

/// Returns what follows the block comment that opens `text`, counting
/// nested `/*` and `*/`. An unclosed comment leaves nothing.
fn skip_block_comment(text: &str) -> &str {
    let mut depth = 0;
    let mut index = 0;
    let bytes = text.as_bytes();
    while index + 1 < bytes.len() {
        match &bytes[index..index + 2] {
            b"/*" => depth += 1,
            b"*/" => depth -= 1,
            _ => {
                index += 1;
                continue;
            }
        }
        index += 2;
        if depth == 0 {
            return &text[index..];
        }
    }
    ""
}
