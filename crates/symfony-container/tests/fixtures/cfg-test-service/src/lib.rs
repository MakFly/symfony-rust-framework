//! The library and its unit tests share one generated container, so a
//! service that only one of them sees cannot be wired.

#[cfg(not(test))]
pub mod live {
    #[symfony_container::service]
    pub struct LiveDb;
}

include!(concat!(env!("OUT_DIR"), "/container.rs"));
