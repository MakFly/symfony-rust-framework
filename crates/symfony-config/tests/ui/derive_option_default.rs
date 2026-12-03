use symfony_config::Config;

#[derive(Config)]
struct AppConfig {
    #[env(default = "x")]
    dsn: Option<String>,
}

fn main() {}
