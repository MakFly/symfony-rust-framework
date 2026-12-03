//! `Mailer` is a service, but its crate does not export it.

pub mod reports;

include!(concat!(env!("OUT_DIR"), "/container.rs"));
