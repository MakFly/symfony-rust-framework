//! A trait with two implementations: `#[as_alias]` picks the injected one.

use std::sync::Arc;

use symfony_container::{as_alias, service};

pub trait Mailer: Send + Sync {
    fn send(&self, to: &str) -> String;
}

#[service]
pub struct SmtpMailer;

#[as_alias]
impl Mailer for SmtpMailer {
    fn send(&self, to: &str) -> String {
        format!("smtp to {to}")
    }
}

#[service]
pub struct NullMailer;

impl Mailer for NullMailer {
    fn send(&self, _to: &str) -> String {
        String::new()
    }
}

#[service]
pub struct Notifier {
    pub mailer: Arc<dyn Mailer>,
}
