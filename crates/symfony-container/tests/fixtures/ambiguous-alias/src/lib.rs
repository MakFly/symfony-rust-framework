//! `Notifier` asks for `dyn Mailer`, which two services implement and
//! neither is marked `#[as_alias]`.

use std::sync::Arc;

use symfony_container::service;

pub trait Mailer: Send + Sync {}

#[service]
pub struct SmtpMailer;

impl Mailer for SmtpMailer {}

#[service]
pub struct SendmailMailer;

impl Mailer for SendmailMailer {}

#[service]
pub struct Notifier {
    pub mailer: Arc<dyn Mailer>,
}

include!(concat!(env!("OUT_DIR"), "/container.rs"));
