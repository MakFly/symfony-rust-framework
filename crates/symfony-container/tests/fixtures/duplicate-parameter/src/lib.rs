//! `MailParameters` and `NewsletterParameters` both declare `sender`.

use symfony_config::Config;
use symfony_container::{parameters, service};

#[parameters]
#[derive(Config)]
pub struct MailParameters {
    #[env("MAILER_SENDER", default = "noreply@example.com")]
    pub sender: String,
}

#[parameters]
#[derive(Config)]
pub struct NewsletterParameters {
    #[env("NEWSLETTER_SENDER", default = "news@example.com")]
    pub sender: String,
}

#[service]
pub struct Mailer {
    #[autowire(param = "sender")]
    pub sender: String,
}

include!(concat!(env!("OUT_DIR"), "/container.rs"));
