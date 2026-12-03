// A secret cannot be recorded with tracing's `%` (Display) sigil.
use symfony_config::Secret;

fn main() {
    let key = Secret::new(String::from("value"));
    tracing::info!(key = %key, "loaded");
}
