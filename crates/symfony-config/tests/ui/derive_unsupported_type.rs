// A field type without `EnvValue` is a compile error, not a runtime one.
use symfony_config::Config;

struct Pool;

#[derive(Config)]
struct AppConfig {
    pool: Pool,
}

fn main() {}
