//! Code generators, the equivalent of Symfony's MakerBundle:
//! `make:controller`, `make:service` and `make:entity` write the skeleton
//! of a new file in the application and register it.
//!
//! - `make:controller <Name>`: `src/Controller/<name>.rs` with a `GET`
//!   route, its `pub mod` line in `src/Controller/mod.rs` and its handler
//!   in the `routes![...]` list of `config/routes.rs`;
//! - `make:service <Name>`: a `#[service]` struct in
//!   `src/Service/<name>.rs`, declared and re-exported by
//!   `src/Service/mod.rs`;
//! - `make:entity <Name> [--field name:Type]...`: the entity in
//!   `src/Entity/<name>.rs` and its repository, a service keeping the
//!   entities in memory until the persistence component, in
//!   `src/Repository/<name>_repository.rs`.
//!
//! They follow the skeleton's layout (PascalCase directories under `src/`,
//! `crate::kernel::Container`, `config/routes.rs`) and work on the project
//! `cargo run` runs them from: `CARGO_MANIFEST_DIR`, or else the nearest
//! directory holding `Cargo.toml` and `src/lib.rs`. A name may be given in
//! any casing (`ProductCategory`, `product-category`); a file that exists
//! is never overwritten, and a command that fails changes no file.
//! Generated files are formatted with rustfmt when it is installed.
//!
//! The commands are `#[service]`s implementing `symfony_console::Command`, so the console
//! registers them with no line. They write into the project's sources, so
//! they exist in debug builds only: a release build has none of them. The
//! `symfony` facade re-exports this crate as `symfony::maker` with its
//! `maker` feature, off by default.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

pub use generate::{make_controller, make_entity, make_service};
pub use naming::{Field, Names};

#[cfg(debug_assertions)]
pub use commands::{MakeController, MakeEntity, MakeService};

mod generate;
mod naming;
mod source;

/// Why a command wrote nothing.
#[derive(Debug, thiserror::Error)]
pub enum MakeError {
    #[error(
        "`{0}` is not a valid name: use ASCII letters, digits, `_` and `-`, starting with a letter"
    )]
    InvalidName(String),
    #[error("`{0}` is a Rust keyword")]
    Keyword(String),
    #[error("every entity already has `id: u64`")]
    IdField,
    #[error("the field `{0}` has no type")]
    MissingType(String),
    #[error("{0} already exists")]
    Exists(String),
    #[error("{0} not found: the command follows the skeleton's layout")]
    Missing(String),
    #[error("config/routes.rs has no `routes![...]` list")]
    NoRouteList,
    #[error("{0} is already listed in config/routes.rs")]
    AlreadyRouted(String),
    #[error(
        "no project found: run the command with `cargo run`, or from a directory holding `Cargo.toml` and `src/lib.rs`"
    )]
    NoProject,
    #[error("{path}: {source}")]
    Io { path: String, source: io::Error },
}

/// Errors are equal by kind; I/O errors by path and [`io::ErrorKind`].
impl PartialEq for MakeError {
    fn eq(&self, other: &Self) -> bool {
        use MakeError::*;
        match (self, other) {
            (InvalidName(a), InvalidName(b))
            | (Keyword(a), Keyword(b))
            | (MissingType(a), MissingType(b))
            | (Exists(a), Exists(b))
            | (Missing(a), Missing(b))
            | (AlreadyRouted(a), AlreadyRouted(b)) => a == b,
            (IdField, IdField) | (NoRouteList, NoRouteList) | (NoProject, NoProject) => true,
            (Io { path: a, source: e }, Io { path: b, source: f }) => {
                a == b && e.kind() == f.kind()
            }
            _ => false,
        }
    }
}

/// What a command did, relative to the project, and what to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub created: Vec<String>,
    pub updated: Vec<String>,
    pub next: String,
}

/// Printed as MakerBundle prints it: a line per file, then the next step.
impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for path in &self.created {
            writeln!(f, " created: {path}")?;
        }
        for path in &self.updated {
            writeln!(f, " updated: {path}")?;
        }
        write!(f, "\n {}", self.next)
    }
}

/// The project the commands write into: `CARGO_MANIFEST_DIR`, which `cargo
/// run` sets, or else the nearest directory from the current one holding
/// `Cargo.toml` and `src/lib.rs`.
pub fn project_dir() -> Result<PathBuf, MakeError> {
    let is_project =
        |dir: &Path| dir.join("Cargo.toml").is_file() && dir.join("src/lib.rs").is_file();
    if let Some(dir) = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from)
        && is_project(&dir)
    {
        return Ok(dir);
    }
    let current = std::env::current_dir().map_err(|_| MakeError::NoProject)?;
    current
        .ancestors()
        .find(|dir| is_project(dir))
        .map(Path::to_owned)
        .ok_or(MakeError::NoProject)
}

#[cfg(debug_assertions)]
/// The console commands; the container names them by this path.
pub mod commands {
    use clap::{Arg, ArgAction, ArgMatches};
    use symfony_console::{Command, CommandError, CommandFuture};
    use symfony_container::service;

    use super::{MakeError, Report, project_dir};

    /// `make:controller <Name>`.
    #[service]
    pub struct MakeController;

    /// `make:service <Name>`.
    #[service]
    pub struct MakeService;

    /// `make:entity <Name> [--field name:Type]...`.
    #[service]
    pub struct MakeEntity;

    impl Command for MakeController {
        fn definition(&self) -> clap::Command {
            clap::Command::new("make:controller")
                .about("Creates a controller with a GET route, listed in config/routes.rs")
                .arg(name_arg(
                    "The controller's name, for example Product or ProductController",
                ))
        }

        fn run(&self, args: ArgMatches) -> CommandFuture<'_> {
            let name = name(&args);
            Box::pin(async move {
                report(project_dir().and_then(|dir| super::make_controller(&dir, &name)))
            })
        }
    }

    impl Command for MakeService {
        fn definition(&self) -> clap::Command {
            clap::Command::new("make:service")
                .about("Creates a #[service] struct in src/Service/")
                .arg(name_arg("The service's name, for example Mailer"))
        }

        fn run(&self, args: ArgMatches) -> CommandFuture<'_> {
            let name = name(&args);
            Box::pin(async move {
                report(project_dir().and_then(|dir| super::make_service(&dir, &name)))
            })
        }
    }

    impl Command for MakeEntity {
        fn definition(&self) -> clap::Command {
            clap::Command::new("make:entity")
                .about("Creates an entity in src/Entity/ and its repository in src/Repository/")
                .arg(name_arg("The entity's name, for example Product"))
                .arg(
                    Arg::new("field")
                        .long("field")
                        .short('f')
                        .value_name("NAME:TYPE")
                        .action(ArgAction::Append)
                        .help("A field besides `id: u64`, for example title or price:f64; a field is a String unless typed"),
                )
        }

        fn run(&self, args: ArgMatches) -> CommandFuture<'_> {
            let name = name(&args);
            let fields: Vec<String> = args
                .get_many::<String>("field")
                .map(|values| values.cloned().collect())
                .unwrap_or_default();
            Box::pin(async move {
                report(project_dir().and_then(|dir| super::make_entity(&dir, &name, &fields)))
            })
        }
    }

    fn name_arg(help: &'static str) -> Arg {
        Arg::new("name")
            .required(true)
            .value_name("NAME")
            .help(help)
    }

    fn name(args: &ArgMatches) -> String {
        args.get_one::<String>("name").cloned().unwrap_or_default()
    }

    /// Prints the report, or the error: the console hides a command's error
    /// (it may hold a secret), and this one holds none.
    fn report(outcome: Result<Report, MakeError>) -> Result<(), CommandError> {
        match outcome {
            Ok(report) => {
                println!("{report}");
                Ok(())
            }
            Err(error) => {
                eprintln!("[ERROR] {error}");
                Err(error.into())
            }
        }
    }
}
