//! `Mailer` injects the parameter `sender_address`, which `Parameters` does
//! not declare.

use symfony_config::Config;
use symfony_container::{parameters, service};

#[parameters]
#[derive(Config)]
pub struct Parameters {
    #[env("MAILER_SENDER", default = "noreply@example.com")]
    pub sender: String,
}

#[service]
pub struct Mailer {
    #[autowire(param = "sender_address")]
    pub sender: String,
}

include!(concat!(env!("OUT_DIR"), "/container.rs"));
