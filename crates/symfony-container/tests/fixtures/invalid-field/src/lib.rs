use symfony_container::service;

pub struct Logger;

#[service]
pub struct Reporter {
    pub logger: Logger,
}

include!(concat!(env!("OUT_DIR"), "/container.rs"));
