//! Loading order, APP_ENV and APP_DEBUG (US-1.2 and US-1.3). Every test gets
//! its own directory and an injected environment map, so they run in
//! parallel without touching the process environment.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use symfony_config::{AppEnv, Config, ConfigError, Environment};

fn dir(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for (file, content) in files {
        fs::write(dir.join(file), content).unwrap();
    }
    dir
}

fn real(vars: &[(&str, &str)]) -> HashMap<String, String> {
    vars.iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// US-1.2: real variable, then `.env.{APP_ENV}.local`, `.env.{APP_ENV}`,
/// `.env.local`, `.env`. Each `Kn` is defined in the n highest layers.
#[test]
fn precedence_matches_symfony_dotenv() {
    let dir = dir(
        "precedence",
        &[
            (".env", "K1=env\nK2=env\nK3=env\nK4=env\nK5=env\n"),
            (".env.local", "K1=local\nK2=local\nK3=local\nK4=local\n"),
            (".env.dev", "K1=dev\nK2=dev\nK3=dev\n"),
            (".env.dev.local", "K1=dev.local\nK2=dev.local\n"),
        ],
    );
    let env = Environment::load_from(real(&[("APP_ENV", "dev"), ("K1", "real")]), &dir).unwrap();

    assert_eq!(env.get("K1"), Some("real"));
    assert_eq!(env.get("K2"), Some("dev.local"));
    assert_eq!(env.get("K3"), Some("dev"));
    assert_eq!(env.get("K4"), Some("local"));
    assert_eq!(env.get("K5"), Some("env"));
}

/// US-1.2: APP_ENV itself may come from `.env`, which then picks the
/// `.env.{APP_ENV}` file, as in Symfony.
#[test]
fn app_env_from_dotenv_selects_the_environment_file() {
    let dir = dir(
        "app_env_from_file",
        &[(".env", "APP_ENV=prod\nK=env\n"), (".env.prod", "K=prod\n")],
    );
    let env = Environment::load_from(HashMap::new(), &dir).unwrap();

    assert_eq!(env.app_env(), AppEnv::Prod);
    assert_eq!(env.get("K"), Some("prod"));
}

#[derive(Config, Debug)]
#[allow(dead_code)]
struct DatabaseConfig {
    database_url: String,
}

/// US-1.2: a missing required variable stops startup before anything
/// listens, and the error names the variable.
#[test]
fn missing_required_variable_stops_startup_and_names_it() {
    let dir = dir("missing", &[(".env", "OTHER=1\n")]);
    let env = Environment::load_from(HashMap::new(), &dir).unwrap();
    let mut started = false;

    let err = env
        .boot(|_config: DatabaseConfig| {
            started = true;
            std::net::TcpListener::bind("127.0.0.1:0").unwrap()
        })
        .unwrap_err();

    assert!(!started);
    assert!(matches!(&err, ConfigError::Missing { name } if name == "DATABASE_URL"));
    assert_eq!(
        err.to_string(),
        "required environment variable DATABASE_URL is not set"
    );
}

/// `$NAME` resolves to the real variable before a file value of the same
/// name; single quotes stay literal.
#[test]
fn expansion_prefers_the_real_variable_over_the_file() {
    let dir = dir(
        "expansion",
        &[
            (".env", "DB_HOST=file-db\nDB_USER=app\n"),
            (
                ".env.prod",
                "DATABASE_URL=\"postgres://${DB_USER}@${DB_HOST}/app\"\nRAW='$DB_HOST'\n",
            ),
        ],
    );
    let env =
        Environment::load_from(real(&[("APP_ENV", "prod"), ("DB_HOST", "real-db")]), &dir).unwrap();

    assert_eq!(env.get("DATABASE_URL"), Some("postgres://app@real-db/app"));
    assert_eq!(env.get("RAW"), Some("$DB_HOST"));
}

/// As in Symfony 7.4, references resolve after every file is merged: a
/// value of `.env` sees the redefinition in `.env.test`.
#[test]
fn expansion_sees_values_from_higher_priority_files() {
    let dir = dir(
        "expansion_late",
        &[
            (
                ".env",
                "DB_HOST=base\nDATABASE_URL=postgres://$DB_HOST/app\n",
            ),
            (".env.test", "DB_HOST=test-db\n"),
        ],
    );
    let env = Environment::load_from(real(&[("APP_ENV", "test")]), &dir).unwrap();

    assert_eq!(env.get("DATABASE_URL"), Some("postgres://test-db/app"));
}

/// The default `dev` is visible to references, as in Symfony.
#[test]
fn default_app_env_is_visible_to_references() {
    let dir = dir("default_env_ref", &[(".env.dev", "QUEUE=jobs-$APP_ENV\n")]);
    let env = Environment::load_from(HashMap::new(), &dir).unwrap();

    assert_eq!(env.get("QUEUE"), Some("jobs-dev"));
}

/// When `.env.local` chooses `test`, its other variables never reach the
/// test environment.
#[test]
fn env_local_choosing_test_does_not_leak_its_variables() {
    let dir = dir(
        "local_chooses_test",
        &[
            (".env", "DATABASE_URL=env\n"),
            (".env.local", "APP_ENV=test\nDATABASE_URL=dev-db\n"),
            (".env.test", "FROM_TEST=1\n"),
        ],
    );
    let env = Environment::load_from(HashMap::new(), &dir).unwrap();

    assert_eq!(env.app_env(), AppEnv::Test);
    assert_eq!(env.get("FROM_TEST"), Some("1"));
    assert_eq!(env.get("DATABASE_URL"), Some("env"));
}

/// As in Symfony, an APP_ENV set by `.env.{APP_ENV}.local` is the final
/// environment, and picks the APP_DEBUG default; it is not overwritten.
#[test]
fn app_env_set_by_a_later_file_is_the_final_environment() {
    let dir = dir(
        "later_app_env",
        &[
            (".env", "APP_ENV=dev\n"),
            (".env.dev.local", "APP_ENV=prod\n"),
        ],
    );
    let env = Environment::load_from(HashMap::new(), &dir).unwrap();

    assert_eq!(env.app_env(), AppEnv::Prod);
    assert_eq!(env.get("APP_ENV"), Some("prod"));
    assert!(!env.debug());
}

#[derive(Config, Debug)]
struct RawConfig {
    r#type: String,
}

/// A raw identifier field reads the variable without the `r#` prefix.
#[test]
fn raw_identifier_field_reads_the_unprefixed_name() {
    let dir = dir("raw_ident", &[(".env", "TYPE=worker\n")]);
    let env = Environment::load_from(HashMap::new(), &dir).unwrap();

    let config: RawConfig = env.config().unwrap();

    assert_eq!(config.r#type, "worker");
}

/// US-1.3: in `test`, `.env.test` is loaded and `.env.local` is ignored.
#[test]
fn test_env_loads_env_test_and_ignores_env_local() {
    let dir = dir(
        "test_env",
        &[
            (".env", "SHARED=env\n"),
            (".env.local", "SHARED=local\nONLY_LOCAL=1\n"),
            (".env.test", "FROM_TEST=1\n"),
        ],
    );
    let env = Environment::load_from(real(&[("APP_ENV", "test")]), &dir).unwrap();

    assert_eq!(env.app_env(), AppEnv::Test);
    assert_eq!(env.get("FROM_TEST"), Some("1"));
    assert_eq!(env.get("SHARED"), Some("env"));
    assert_eq!(env.get("ONLY_LOCAL"), None);
}

/// US-1.3: APP_DEBUG defaults to 0 in `prod` and 1 in `dev`.
#[test]
fn app_debug_defaults_follow_app_env() {
    let dir = dir("debug_defaults", &[]);

    let prod = Environment::load_from(real(&[("APP_ENV", "prod")]), &dir).unwrap();
    assert!(!prod.debug());
    assert_eq!(prod.get("APP_DEBUG"), Some("0"));

    let dev = Environment::load_from(HashMap::new(), &dir).unwrap();
    assert_eq!(dev.app_env(), AppEnv::Dev);
    assert!(dev.debug());
    assert_eq!(dev.get("APP_DEBUG"), Some("1"));
}

/// US-1.3: an explicit APP_DEBUG wins over the default.
#[test]
fn explicit_app_debug_overrides_the_default() {
    let dir = dir("debug_explicit", &[(".env", "APP_DEBUG=1\n")]);

    let env = Environment::load_from(real(&[("APP_ENV", "prod")]), &dir).unwrap();

    assert!(env.debug());
}

/// An unknown APP_ENV is rejected before it is used as a file name.
#[test]
fn unknown_app_env_is_rejected() {
    let dir = dir("unknown_env", &[]);

    let err = Environment::load_from(real(&[("APP_ENV", "../etc")]), &dir).unwrap_err();

    assert_eq!(
        err.to_string(),
        "environment variable APP_ENV is invalid: expected dev, test or prod"
    );
}
