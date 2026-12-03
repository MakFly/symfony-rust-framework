//! Values injected with `#[autowire]`: environment variables converted to
//! the field type, and a parameter.

use std::sync::Arc;

use bundle::log::Logger;
use symfony_config::Config;
use symfony_container::{Url, parameters, service};

#[parameters]
#[derive(Config)]
pub struct Parameters {
    #[env("MAILER_SENDER", default = "noreply@example.com")]
    pub sender: String,
}

#[service]
pub struct SmtpSettings {
    #[autowire(env = "SMTP_PORT")]
    pub port: u16,
    #[autowire(env = "SMTP_TLS")]
    pub tls: bool,
    #[autowire(env = "SMTP_URL")]
    pub url: Url,
    #[autowire(param = "sender")]
    pub sender: String,
    pub logger: Arc<Logger>,
}

/// Its values are read at startup and given to each new instance.
#[service(scope = "request")]
pub struct RequestSettings {
    #[autowire(env = "SMTP_PORT")]
    pub port: u16,
    pub settings: Arc<SmtpSettings>,
}
