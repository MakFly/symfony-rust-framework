use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;

use crate::{ConfigError, EnvValue, FromEnvironment};

/// The application environment chosen with `APP_ENV`. Defaults to `dev`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AppEnv {
    Dev,
    Test,
    Prod,
}

impl AppEnv {
    pub fn as_str(self) -> &'static str {
        match self {
            AppEnv::Dev => "dev",
            AppEnv::Test => "test",
            AppEnv::Prod => "prod",
        }
    }
}

impl EnvValue for AppEnv {
    fn parse_env(raw: &str) -> Result<Self, String> {
        match raw {
            "dev" => Ok(AppEnv::Dev),
            "test" => Ok(AppEnv::Test),
            "prod" => Ok(AppEnv::Prod),
            _ => Err("expected dev, test or prod".to_owned()),
        }
    }
}

/// Resolved variables plus `APP_ENV` and the debug flag.
///
/// `Debug` lists variable names only, never their values.
pub struct Environment {
    vars: HashMap<String, String>,
    app_env: AppEnv,
    debug: bool,
}

impl Environment {
    /// Loads the process environment and the `.env` files of `dir`.
    /// Variables whose name or value is not UTF-8 are ignored.
    pub fn load(dir: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let real = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        Self::load_from(real, dir)
    }

    /// Loads `real` (the variables that are really set) and the `.env` files
    /// of `dir`, with the precedence of Symfony's `Dotenv::loadEnv`, highest
    /// first: real variable, `.env.{APP_ENV}.local`, `.env.{APP_ENV}`,
    /// `.env.local` (skipped when `APP_ENV` is `test`), `.env`. A missing file
    /// is skipped.
    ///
    /// `APP_DEBUG` defaults to `0` in `prod` and `1` elsewhere, as in
    /// Symfony's `bootEnv`. The resolved `APP_ENV` and `APP_DEBUG` (`0` or
    /// `1`) are readable as variables.
    pub fn load_from(
        real: HashMap<String, String>,
        dir: impl AsRef<Path>,
    ) -> Result<Self, ConfigError> {
        let dir = dir.as_ref();
        let mut files = HashMap::new();
        read_dotenv(&dir.join(".env"), &mut files)?;

        let lookup = |files: &HashMap<String, String>, name: &str| {
            real.get(name).or_else(|| files.get(name)).cloned()
        };
        let mut env_name = lookup(&files, "APP_ENV").unwrap_or_else(|| "dev".to_owned());
        if env_name != "test" {
            read_dotenv(&dir.join(".env.local"), &mut files)?;
            // `.env.local` may choose the environment, as in Symfony.
            env_name = lookup(&files, "APP_ENV").unwrap_or(env_name);
        }
        // Validated before it becomes part of a file name.
        let app_env = AppEnv::parse_env(&env_name).map_err(|reason| ConfigError::Invalid {
            name: "APP_ENV".to_owned(),
            reason,
        })?;
        read_dotenv(&dir.join(format!(".env.{env_name}")), &mut files)?;
        read_dotenv(&dir.join(format!(".env.{env_name}.local")), &mut files)?;

        let mut vars = files;
        vars.extend(real);
        let debug = match vars.get("APP_DEBUG") {
            Some(raw) => bool::parse_env(raw).map_err(|reason| ConfigError::Invalid {
                name: "APP_DEBUG".to_owned(),
                reason,
            })?,
            None => app_env != AppEnv::Prod,
        };
        vars.insert("APP_ENV".to_owned(), app_env.as_str().to_owned());
        vars.insert(
            "APP_DEBUG".to_owned(),
            if debug { "1" } else { "0" }.to_owned(),
        );

        Ok(Self {
            vars,
            app_env,
            debug,
        })
    }

    pub fn app_env(&self) -> AppEnv {
        self.app_env
    }

    /// Whether debug output (stack traces, internal messages) may be shown.
    pub fn debug(&self) -> bool {
        self.debug
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.vars.get(name).map(String::as_str)
    }

    /// Fills a configuration struct, usually one that derives `Config`.
    pub fn config<C: FromEnvironment>(&self) -> Result<C, ConfigError> {
        C::from_environment(self)
    }

    /// Parses a variable that must be set.
    pub fn required<T: EnvValue>(&self, name: &str) -> Result<T, ConfigError> {
        self.optional(name)?.ok_or_else(|| ConfigError::Missing {
            name: name.to_owned(),
        })
    }

    /// Parses a variable that may be absent.
    pub fn optional<T: EnvValue>(&self, name: &str) -> Result<Option<T>, ConfigError> {
        self.get(name).map(|raw| parse(name, raw)).transpose()
    }

    /// Parses a variable, or `default` when it is absent.
    pub fn with_default<T: EnvValue>(&self, name: &str, default: &str) -> Result<T, ConfigError> {
        parse(name, self.get(name).unwrap_or(default))
    }
}

impl fmt::Debug for Environment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<&str> = self.vars.keys().map(String::as_str).collect();
        names.sort_unstable();
        f.debug_struct("Environment")
            .field("app_env", &self.app_env)
            .field("debug", &self.debug)
            .field("names", &names)
            .finish()
    }
}

fn parse<T: EnvValue>(name: &str, raw: &str) -> Result<T, ConfigError> {
    T::parse_env(raw).map_err(|reason| ConfigError::Invalid {
        name: name.to_owned(),
        reason,
    })
}

/// Merges the entries of one dotenv file into `into`, later files winning.
/// Error reasons never quote the file's content, which may hold secrets.
fn read_dotenv(path: &Path, into: &mut HashMap<String, String>) -> Result<(), ConfigError> {
    let file_error = |reason: String| ConfigError::File {
        path: path.to_owned(),
        reason,
    };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(file_error(err.to_string())),
    };
    for (entry, item) in dotenvy::from_read_iter(file).enumerate() {
        let (key, value) = item.map_err(|err| {
            file_error(match err {
                dotenvy::Error::LineParse(_, index) => {
                    format!("syntax error at character {index} of the line after entry {entry}")
                }
                other => other.to_string(),
            })
        })?;
        into.insert(key, value);
    }
    Ok(())
}
