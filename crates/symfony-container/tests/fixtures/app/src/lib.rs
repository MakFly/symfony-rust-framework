//! An application whose services live in modules and use the bundle's.

pub mod services;

include!(concat!(env!("OUT_DIR"), "/container.rs"));
