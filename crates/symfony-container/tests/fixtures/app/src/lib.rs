//! An application whose services live in modules and use the bundle's.

pub mod services;

use std::collections::HashMap;
use std::sync::Arc;

use services::{Greeting, Welcome};
use symfony_config::Environment;
use symfony_container::Provide;

/// The variables the fixture's services read, valid, with `overrides` on top.
pub fn environment_with(overrides: &[(&str, &str)]) -> Environment {
    let mut vars = HashMap::from([
        ("SMTP_PORT".to_owned(), "2525".to_owned()),
        ("SMTP_TLS".to_owned(), "yes".to_owned()),
        (
            "SMTP_URL".to_owned(),
            "smtp://mailer:secret@mail.example.com:2525".to_owned(),
        ),
    ]);
    for (name, value) in overrides {
        vars.insert((*name).to_owned(), (*value).to_owned());
    }
    Environment::load_from(vars, "/nonexistent").expect("valid fixture environment")
}

pub fn environment() -> Environment {
    environment_with(&[])
}

impl Provide<dyn Greeting> for Container {
    fn provide(&self) -> Arc<dyn Greeting> {
        self.get::<Welcome>()
    }
}

include!(concat!(env!("OUT_DIR"), "/container.rs"));
