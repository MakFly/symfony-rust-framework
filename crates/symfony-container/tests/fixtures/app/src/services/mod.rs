pub mod request;

use std::sync::Arc;

use bundle::greeting::Greeter;
use bundle::log::Logger;
use symfony_container::service;

#[service]
pub struct Welcome {
    pub greeter: Arc<Greeter>,
    pub logger: Arc<Logger>,
}

impl Welcome {
    pub fn welcome(&self, name: &str) -> String {
        self.greeter.greet(name)
    }
}
