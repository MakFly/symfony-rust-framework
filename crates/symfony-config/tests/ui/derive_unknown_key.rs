use symfony_config::Config;

#[derive(Config)]
struct AppConfig {
    #[env("PORT", defalt = "8080")]
    port: u16,
}

fn main() {}
