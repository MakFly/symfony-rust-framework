use symfony_container::service;

#[service]
pub struct Logger;

impl Logger {
    pub fn format(&self, line: &str) -> String {
        format!("[log] {line}")
    }
}
