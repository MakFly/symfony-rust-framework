use symfony_container::service;

#[service(scope = "session")]
pub struct Cart;

fn main() {}
