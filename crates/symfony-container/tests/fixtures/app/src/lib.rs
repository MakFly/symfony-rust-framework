//! An application whose services live in modules and use the bundle's.

pub mod services;

use std::sync::Arc;

use services::{Greeting, Welcome};
use symfony_container::Provide;

impl Provide<dyn Greeting> for Container {
    fn provide(&self) -> Arc<dyn Greeting> {
        self.get::<Welcome>()
    }
}

include!(concat!(env!("OUT_DIR"), "/container.rs"));
