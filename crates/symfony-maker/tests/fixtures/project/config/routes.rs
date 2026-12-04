use std::sync::Arc;

use symfony::routing::{Routes, routes};

use crate::controller;
use crate::kernel::Container;

pub fn routes() -> Routes<Arc<Container>> {
    routes![controller::home::index]
}
