use std::sync::Arc;

use symfony_container::service;
use symfony_container_fixture_unexported::Mailer;

#[service]
pub struct Reporter {
    pub mailer: Arc<Mailer>,
}
