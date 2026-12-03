use std::sync::Arc;

use symfony_container::service;

#[service]
pub struct Logger;

#[service]
pub struct Reporter(pub Arc<Logger>);

include!(concat!(env!("OUT_DIR"), "/container.rs"));
