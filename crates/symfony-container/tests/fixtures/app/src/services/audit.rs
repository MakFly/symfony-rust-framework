//! Application services that use the bundle's traits.

use std::sync::Arc;

use bundle::handler::{Clock, Handler};
use symfony_container::{service, tag};

#[service]
pub struct AuditHandler;

#[tag(priority = 5)]
impl Handler for AuditHandler {
    fn name(&self) -> &'static str {
        "audit"
    }
}

#[service]
pub struct Stamp {
    pub clock: Arc<dyn Clock>,
}
