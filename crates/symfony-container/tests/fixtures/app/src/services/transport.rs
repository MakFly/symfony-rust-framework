//! A decorated trait: `Retrying` wraps `Logging`, which wraps `Smtp`.

use std::sync::Arc;

use symfony_container::{decorates, service};

pub trait Transport: Send + Sync {
    fn deliver(&self) -> String;
}

#[service]
pub struct SmtpTransport;

impl Transport for SmtpTransport {
    fn deliver(&self) -> String {
        "smtp".to_owned()
    }
}

/// The highest priority: wraps the implementation.
#[service]
#[decorates(dyn Transport, priority = 10)]
pub struct LoggingTransport {
    pub inner: Arc<dyn Transport>,
}

impl Transport for LoggingTransport {
    fn deliver(&self) -> String {
        format!("logged({})", self.inner.deliver())
    }
}

#[service]
#[decorates(dyn Transport)]
pub struct RetryingTransport {
    pub inner: Arc<dyn Transport>,
}

impl Transport for RetryingTransport {
    fn deliver(&self) -> String {
        format!("retried({})", self.inner.deliver())
    }
}

#[service]
pub struct Newsletter {
    pub transport: Arc<dyn Transport>,
}
