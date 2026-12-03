use std::sync::Arc;

use symfony_container::service;

pub struct Mailer;

#[service]
pub struct Reporter {
    mailer: Arc<Mailer>,
}

fn main() {}
