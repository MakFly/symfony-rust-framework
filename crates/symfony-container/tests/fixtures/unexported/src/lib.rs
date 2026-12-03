//! Declares a service but has no `links` and no build script: nothing
//! exports `Mailer` to the crates that depend on it.

use symfony_container::service;

#[service]
pub struct Mailer;
