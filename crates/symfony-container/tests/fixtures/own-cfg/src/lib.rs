//! `Tls` exists only under the cfg this crate's own build script enables.

use std::sync::Arc;

use symfony_container::service;

#[cfg(has_tls)]
#[service]
pub struct Tls;

#[service]
pub struct Client {
    pub tls: Arc<Tls>,
}

include!(concat!(env!("OUT_DIR"), "/container.rs"));
