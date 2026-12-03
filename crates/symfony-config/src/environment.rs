use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use crate::dotenv::{self, Part, Raw, Resolver};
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
    ///
    /// A real variable whose value is not UTF-8 is an error naming it: it
    /// must not fall back to a lower-priority value. Variables whose name is
    /// not UTF-8 cannot be configured and are ignored.
    pub fn load(dir: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::load_from(real_from_os(std::env::vars_os())?, dir)
    }

    /// Loads `real` (the variables that are really set) and the `.env` files
    /// of `dir`, with the precedence of Symfony's `Dotenv::loadEnv`, highest
    /// first: real variable, `.env.{APP_ENV}.local`, `.env.{APP_ENV}`,
    /// `.env.local` (skipped when `APP_ENV` is `test`), `.env`. A missing file
    /// is skipped. As in Symfony 7.4, `$NAME` in a file resolves after every
    /// file is merged: to the real variable, else to the final file value.
    ///
    /// `APP_ENV` is read from the real variables or `.env`, then `.env.local`
    /// may change it. When `.env.local` chooses `test`, its other variables
    /// are dropped, so a test run never sees them (Symfony would keep them).
    /// As in Symfony, `.env.{APP_ENV}` and `.env.{APP_ENV}.local` may still
    /// set `APP_ENV`: the final value is the environment and picks the
    /// `APP_DEBUG` default, even though the files of the first one were read.
    ///
    /// `APP_DEBUG` defaults to `0` in `prod` and `1` elsewhere, as in
    /// Symfony's `bootEnv`. The resolved `APP_ENV` and `APP_DEBUG` (`0` or
    /// `1`) are readable as variables.
    pub fn load_from(
        real: HashMap<String, String>,
        dir: impl AsRef<Path>,
    ) -> Result<Self, ConfigError> {
        let dir = dir.as_ref();
        let app_env_in = |files: &HashMap<String, Raw>| Resolver::new(&real, files).get("APP_ENV");
        let mut files = HashMap::new();
        read_dotenv(&dir.join(".env"), &mut files)?;

        // As in Symfony, the default is stored like a file value, so files
        // can refer to `$APP_ENV`.
        let mut env_name = match app_env_in(&files)? {
            Some(name) => name,
            None => {
                files.insert("APP_ENV".to_owned(), literal("dev"));
                "dev".to_owned()
            }
        };
        if env_name != "test" {
            let mut with_local = files.clone();
            read_dotenv(&dir.join(".env.local"), &mut with_local)?;
            env_name = app_env_in(&with_local)?.unwrap_or(env_name);
            if env_name == "test" {
                files.insert("APP_ENV".to_owned(), literal("test"));
            } else {
                files = with_local;
            }
        }
        // Validated before it becomes part of a file name.
        parse_var::<AppEnv>("APP_ENV", &env_name)?;
        read_dotenv(&dir.join(format!(".env.{env_name}")), &mut files)?;
        read_dotenv(&dir.join(format!(".env.{env_name}.local")), &mut files)?;

        // References resolve only now, against the final merge.
        let mut resolver = Resolver::new(&real, &files);
        let mut vars = HashMap::new();
        for name in files.keys().chain(real.keys()) {
            if let Some(value) = resolver.get(name)? {
                vars.insert(name.clone(), value);
            }
        }
        let app_env = parse_var::<AppEnv>("APP_ENV", &vars["APP_ENV"])?;
        let debug = match vars.get("APP_DEBUG") {
            Some(raw) => parse_var::<bool>("APP_DEBUG", raw)?,
            None => app_env != AppEnv::Prod,
        };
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

    /// The startup gate: fills the configuration, then runs `start` with it.
    /// When a variable is missing or invalid, `start` never runs (nothing
    /// binds or listens) and the error names the variable.
    pub fn boot<C: FromEnvironment, R>(
        &self,
        start: impl FnOnce(C) -> R,
    ) -> Result<R, ConfigError> {
        self.config().map(start)
    }

    /// Parses a variable that must be set.
    pub fn required<T: EnvValue>(&self, name: &str) -> Result<T, ConfigError> {
        self.optional(name)?.ok_or_else(|| ConfigError::Missing {
            name: name.to_owned(),
        })
    }

    /// Parses a variable that may be absent.
    pub fn optional<T: EnvValue>(&self, name: &str) -> Result<Option<T>, ConfigError> {
        self.get(name).map(|raw| parse_var(name, raw)).transpose()
    }

    /// Parses a variable, or `default` when it is absent.
    pub fn with_default<T: EnvValue>(&self, name: &str, default: &str) -> Result<T, ConfigError> {
        parse_var(name, self.get(name).unwrap_or(default))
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

fn parse_var<T: EnvValue>(name: &str, raw: &str) -> Result<T, ConfigError> {
    T::parse_env(raw).map_err(|reason| ConfigError::Invalid {
        name: name.to_owned(),
        reason,
    })
}

fn real_from_os(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> Result<HashMap<String, String>, ConfigError> {
    let mut real = HashMap::new();
    for (name, value) in vars {
        let Ok(name) = name.into_string() else {
            continue;
        };
        let value = value.into_string().map_err(|_| ConfigError::Invalid {
            name: name.clone(),
            reason: "the value is not valid UTF-8".to_owned(),
        })?;
        real.insert(name, value);
    }
    Ok(real)
}

fn literal(value: &str) -> Raw {
    vec![Part::Literal(value.to_owned())]
}

/// Merges the raw entries of one dotenv file into `into`, later files
/// winning. Error reasons never quote the file's content, which may hold
/// secrets.
fn read_dotenv(path: &Path, into: &mut HashMap<String, Raw>) -> Result<(), ConfigError> {
    let file_error = |reason: String| ConfigError::File {
        path: path.to_owned(),
        reason,
    };
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(file_error(err.to_string())),
    };
    let entries = dotenv::parse(&content)
        .map_err(|err| file_error(format!("{} on line {}", err.message, err.line)))?;
    into.extend(entries);
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    use super::*;

    #[test]
    fn non_utf8_real_value_is_an_error_naming_it() {
        let vars = [(
            OsString::from("DATA_DIR"),
            OsString::from_vec(b"/srv/\xff".to_vec()),
        )];

        let err = real_from_os(vars).unwrap_err();

        assert_eq!(
            err.to_string(),
            "environment variable DATA_DIR is invalid: the value is not valid UTF-8"
        );
    }
}
