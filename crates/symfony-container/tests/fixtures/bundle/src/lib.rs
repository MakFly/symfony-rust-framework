//! A provider: its build script exports `Logger` and `Greeter` to the build
//! scripts of the crates that depend on it.

pub mod log;

pub mod greeting {
    use std::sync::Arc;

    use symfony_container::service;

    use crate::log::Logger;

    #[service]
    pub struct Greeter {
        logger: Arc<Logger>,
    }

    impl Greeter {
        pub fn greet(&self, name: &str) -> String {
            self.logger.format(&format!("Hello, {name}"))
        }

        pub fn logger(&self) -> &Arc<Logger> {
            &self.logger
        }
    }
}
