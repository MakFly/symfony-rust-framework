//! The runtime is a dependency under the key `di`.

#[di::service]
pub struct Logger;

include!(concat!(env!("OUT_DIR"), "/container.rs"));
