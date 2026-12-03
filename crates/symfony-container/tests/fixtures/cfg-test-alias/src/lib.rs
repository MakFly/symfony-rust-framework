//! The service attribute is imported for unit tests only, so `TestOnly` is a
//! service in one of the two builds that share the generated container.

#[cfg(test)]
use symfony_container::service as wired;

#[cfg(test)]
#[wired]
pub struct TestOnly;

include!(concat!(env!("OUT_DIR"), "/container.rs"));
