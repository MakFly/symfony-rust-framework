use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

/// A type a configuration field can be parsed into from a raw variable.
///
/// The error is a reason shown next to the variable name; it must not
/// repeat the raw value, which may be a secret.
pub trait EnvValue: Sized {
    fn parse_env(raw: &str) -> Result<Self, String>;
}

/// Parses with [`FromStr`](std::str::FromStr), the error as text. Generic,
/// so that for `String`, whose error is `Infallible`, the `to_string` call
/// is not unreachable code.
fn parse_from_str<T>(raw: &str) -> Result<T, String>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    raw.parse().map_err(|err: T::Err| err.to_string())
}

macro_rules! from_str_values {
    ($($ty:ty),* $(,)?) => {$(
        impl EnvValue for $ty {
            fn parse_env(raw: &str) -> Result<Self, String> {
                parse_from_str(raw)
            }
        }
    )*};
}

from_str_values!(
    String, PathBuf, IpAddr, SocketAddr, u8, u16, u32, u64, usize, i8, i16, i32, i64, isize, f32,
    f64,
);

/// Booleans follow PHP's `FILTER_VALIDATE_BOOLEAN`, as Symfony does for
/// `APP_DEBUG` and `%env(bool:...)%`; anything else is rejected.
impl EnvValue for bool {
    fn parse_env(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => Ok(true),
            "0" | "false" | "off" | "no" | "" => Ok(false),
            _ => Err("expected 1, 0, true, false, on, off, yes or no".to_owned()),
        }
    }
}
