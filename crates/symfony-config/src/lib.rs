//! Typed configuration loaded from the environment and .env files, APP_ENV and APP_DEBUG (US-1.2 and US-1.3, DEV-SFR-3 and DEV-SFR-4).
//!
//! [`Environment::load`] reads the process environment and the `.env` files
//! of a directory with the precedence of Symfony's `Dotenv::loadEnv`, then
//! resolves [`AppEnv`] and the debug flag. A struct deriving [`Config`] is
//! filled from it with [`Environment::config`]:
//!
//! ```
//! use std::collections::HashMap;
//! use symfony_config::{Config, Environment, Secret};
//!
//! #[derive(Config, Debug)]
//! struct AppConfig {
//!     database_url: String,
//!     #[env("HTTP_PORT", default = "8080")]
//!     port: u16,
//!     api_key: Secret<String>,
//!     sentry_dsn: Option<String>,
//! }
//!
//! let real = HashMap::from([
//!     ("APP_ENV".to_owned(), "prod".to_owned()),
//!     ("DATABASE_URL".to_owned(), "sqlite::memory:".to_owned()),
//!     ("API_KEY".to_owned(), "hunter2".to_owned()),
//! ]);
//! let env = Environment::load_from(real, "/nonexistent").unwrap();
//! let config: AppConfig = env.config().unwrap();
//! assert_eq!(config.port, 8080);
//! assert!(!env.debug());
//! assert!(!format!("{config:?}").contains("hunter2"));
//! ```

mod dotenv;
mod environment;
mod secret;
mod value;

pub use environment::{AppEnv, Environment};
pub use secret::Secret;
pub use symfony_config_macros::Config;
pub use value::EnvValue;

use std::path::PathBuf;

/// A configuration struct filled from an [`Environment`], usually through
/// `#[derive(Config)]`.
pub trait FromEnvironment: Sized {
    fn from_environment(env: &Environment) -> Result<Self, ConfigError>;
}

/// Why the configuration could not be loaded. Messages never contain a
/// variable's value, so they are safe to log.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("required environment variable {name} is not set")]
    Missing { name: String },
    #[error("environment variable {name} is invalid: {reason}")]
    Invalid { name: String, reason: String },
    #[error("cannot read {}: {reason}", path.display())]
    File { path: PathBuf, reason: String },
}
