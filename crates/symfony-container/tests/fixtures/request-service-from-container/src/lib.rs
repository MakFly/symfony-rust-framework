use std::sync::Arc;

use symfony_container::service;

#[service(scope = "request")]
pub struct Session;

/// A request-scoped service is only provided by `RequestScope`.
pub fn session(container: &Container) -> Arc<Session> {
    container.get::<Session>()
}

include!(concat!(env!("OUT_DIR"), "/container.rs"));
