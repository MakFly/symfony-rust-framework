// The future returned by `trace_query` holds the SQL parameters: it must
// not implement `Debug`, so logging it cannot print them.
use std::future::ready;

fn main() {
    let query = symfony_telemetry::sql::trace_query("sqlite", "SELECT 1", "secret", ready);
    println!("{query:?}");
}
