//! The bundle also declares `Greeter`; the app lists the bundle only in
//! its Cargo.toml.

use symfony_container::service;

#[service]
pub struct Greeter;

include!(concat!(env!("OUT_DIR"), "/container.rs"));
