pub mod audit;
pub mod export;
pub mod mail;
pub mod request;
pub mod settings;
pub mod transport;

use std::sync::Arc;

use bundle::greeting::Greeter;
use bundle::log::Logger;
use symfony_container::service;

#[service]
pub struct Welcome {
    pub greeter: Arc<Greeter>,
    pub logger: Arc<Logger>,
}

/// Resolved as a trait object through a hand-written `Provide<dyn Greeting>`.
pub trait Greeting: Send + Sync {
    fn hello(&self) -> String;
}

impl Greeting for Welcome {
    fn hello(&self) -> String {
        self.welcome("you")
    }
}

impl Welcome {
    pub fn welcome(&self, name: &str) -> String {
        self.greeter.greet(name)
    }
}
