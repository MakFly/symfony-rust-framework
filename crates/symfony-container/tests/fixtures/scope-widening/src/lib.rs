use std::sync::Arc;

use symfony_container::service;

#[service(scope = "request")]
pub struct Session;

#[service]
pub struct Cart {
    pub session: Arc<Session>,
}

include!(concat!(env!("OUT_DIR"), "/container.rs"));
