//! US-11.1: SQL is traced without parameter values.

mod common;

use common::Recorder;
use symfony_telemetry::sql::sql_span;
use tracing_subscriber::layer::SubscriberExt;

#[test]
fn sql_span_records_statement_without_parameter_values() {
    let recorder = Recorder::default();
    let subscriber = tracing_subscriber::registry().with(recorder.clone());
    let statement = "SELECT id FROM users WHERE email = $1 AND password_hash = $2";
    let params = ["alice@example.com", "s3cr3t-hash"];

    tracing::subscriber::with_default(subscriber, || {
        let span = sql_span("postgresql", statement);
        let _entered = span.enter();
        // Stand-in for the driver call that binds `params`.
        assert_eq!(params.len(), 2);
        tracing::info!("query executed");
    });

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
        for param in params {
            assert!(
                !value.contains(param),
                "parameter value leaked in {span}.{field}: {value}"
            );
        }
    }
}
