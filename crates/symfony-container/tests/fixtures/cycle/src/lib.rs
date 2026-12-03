use std::sync::Arc;

use symfony_container::service;

#[service]
pub struct First {
    pub second: Arc<Second>,
}

#[service]
pub struct Second {
    pub first: Arc<First>,
}

include!(concat!(env!("OUT_DIR"), "/container.rs"));
