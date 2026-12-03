//! US-11.1: SQL is traced without parameter values.

mod common;

use std::future::{Future, ready};

use common::Recorder;
use symfony_telemetry::sql::{sql_span, trace_query};
use tracing_subscriber::layer::SubscriberExt;

#[tokio::test]
async fn sql_span_records_statement_without_parameter_values() {
    let recorder = Recorder::default();
    let subscriber = tracing_subscriber::registry().with(recorder.clone());
    let _guard = tracing::subscriber::set_default(subscriber);
    let statement = "SELECT id FROM users WHERE email = $1 AND password_hash = $2";
    let params = vec!["alice@example.com".to_owned(), "s3cr3t-hash".to_owned()];

    // The driver stand-in receives the values inside the span.
    let bound = trace_query("postgresql", statement, params.clone(), |params| {
        tracing::info!(count = params.len(), "query executed");
        ready(params)
    })
    .await;

    assert_eq!(bound, params, "the values reached the driver");
    assert_eq!(recorder.value("db.query.text").as_deref(), Some(statement));
    assert_eq!(
        recorder.value("db.system.name").as_deref(),
        Some("postgresql")
    );
    assert_eq!(
        recorder.value("db.operation.name").as_deref(),
        Some("SELECT")
    );
    for (span, field, value) in recorder.fields() {
        for param in &params {
            assert!(
                !value.contains(param.as_str()),
                "parameter value leaked in {span}.{field}: {value}"
            );
        }
    }
}

#[test]
fn operation_name_skips_leading_comments() {
    let recorder = Recorder::default();
    let subscriber = tracing_subscriber::registry().with(recorder.clone());

    tracing::subscriber::with_default(subscriber, || {
        drop(sql_span(
            "sqlite",
            "/*batch*/ -- nightly\n  select id FROM users",
        ));
    });

    assert_eq!(
        recorder.value("db.operation.name").as_deref(),
        Some("SELECT")
    );
    assert_eq!(recorder.value("otel.name").as_deref(), Some("SELECT"));
}

#[tokio::test]
async fn trace_query_runs_the_synchronous_driver_call_inside_the_span() {
    let recorder = Recorder::default();
    let subscriber = tracing_subscriber::registry().with(recorder.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    trace_query("sqlite", "DELETE FROM sessions", (), |()| {
        tracing::info!("driver bind");
        ready(())
    })
    .await;

    let fields = recorder.fields();
    let (event, _, _) = fields
        .iter()
        .find(|(_, field, value)| field == "message" && value == "driver bind")
        .expect("the driver event");
    assert!(
        fields
            .iter()
            .any(|(owner, field, value)| owner == event && field == "span" && value == "sql"),
        "driver event outside the SQL span: {fields:?}"
    );
}

#[test]
fn operation_name_skips_nested_comments() {
    let recorder = Recorder::default();
    let subscriber = tracing_subscriber::registry().with(recorder.clone());

    tracing::subscriber::with_default(subscriber, || {
        drop(sql_span(
            "postgresql",
            "/* lot /* detail */ resume */ SELECT 1",
        ));
    });

    assert_eq!(
        recorder.value("db.operation.name").as_deref(),
        Some("SELECT")
    );
}

#[test]
fn trace_query_future_does_not_expose_parameters() {
    trybuild::TestCases::new().compile_fail("tests/ui/trace_query_not_debug.rs");
}

/// Compiles only if the future does not borrow `statement`.
fn delete_by_table(table: &str) -> impl Future<Output = ()> + use<> {
    let statement = format!("DELETE FROM {table}");
    trace_query("sqlite", &statement, (), |()| ready(()))
}

#[tokio::test]
async fn trace_query_future_outlives_a_local_statement() {
    delete_by_table("sessions").await;
}
