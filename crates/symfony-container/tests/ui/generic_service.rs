use std::sync::Arc;

use symfony_container::service;

#[service]
pub struct Cache<T> {
    inner: Arc<T>,
}

fn main() {}
