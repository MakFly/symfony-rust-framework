//! `Mailer` logs to the channel `billing`, which `channels!` does not
//! declare.

use symfony_container::service;
use symfony_log::Logger;

symfony_log::channels!("mailer");

#[service]
pub struct Mailer {
    #[autowire(channel = "billing")]
    pub logger: Logger,
}

include!(concat!(env!("OUT_DIR"), "/container.rs"));
