use std::sync::Arc;

use bundle::log::Logger;
use symfony_container::service;

use super::Welcome;

#[service(scope = "request")]
pub struct RequestContext {
    pub logger: Arc<Logger>,
}

#[service(scope = "request")]
pub struct Handler {
    pub context: Arc<RequestContext>,
    pub welcome: Arc<Welcome>,
}
