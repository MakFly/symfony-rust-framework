//! A bundle trait the application implements too: `Dispatcher` collects
//! every handler, the bundle's and the application's.

use symfony_container::{Tagged, as_alias, autoconfigure_tag, service};

#[autoconfigure_tag]
pub trait Handler: Send + Sync {
    fn name(&self) -> &'static str;
}

#[service]
pub struct StderrHandler;

impl Handler for StderrHandler {
    fn name(&self) -> &'static str {
        "stderr"
    }
}

#[service]
pub struct Dispatcher {
    pub handlers: Tagged<dyn Handler>,
}

pub trait Clock: Send + Sync {
    fn now(&self) -> u64;
}

#[service]
pub struct SystemClock;

#[as_alias]
impl Clock for SystemClock {
    fn now(&self) -> u64 {
        42
    }
}
