use std::fmt;

use crate::EnvValue;

/// A configuration value that never shows in `Debug` output, logs or traces.
///
/// `Debug` prints `Secret([REDACTED])`. There is no `Display`, so
/// `format!("{}")` and tracing's `%field` do not compile. Read the value with
/// [`Secret::expose`] where it is used, never where it is logged.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret<T>(T);

impl<T> Secret<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &T {
        &self.0
    }
}

impl<T> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([REDACTED])")
    }
}

/// The parse reason of the inner type is dropped: it could quote the value.
impl<T: EnvValue> EnvValue for Secret<T> {
    fn parse_env(raw: &str) -> Result<Self, String> {
        T::parse_env(raw)
            .map(Secret)
            .map_err(|_| "the secret value could not be parsed".to_owned())
    }
}
