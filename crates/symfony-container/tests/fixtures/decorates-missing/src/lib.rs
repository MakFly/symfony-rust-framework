//! `AuditMailer` decorates `dyn Mailer`, which no service implements.

use std::sync::Arc;

use symfony_container::{decorates, service};

pub trait Mailer: Send + Sync {}

#[service]
#[decorates(dyn Mailer)]
pub struct AuditMailer {
    pub inner: Arc<dyn Mailer>,
}

impl Mailer for AuditMailer {}

include!(concat!(env!("OUT_DIR"), "/container.rs"));
