//! The single application binary and its subcommands (US-11.3, DEV-SFR-65);
//! commands registered by autoconfiguration (US-1.0, DEV-SFR-78).
//!
//! The application's `main` builds an [`Application`], registers its
//! commands and calls [`Application::run_from_env`]. `serve` comes from
//! [`ServeCommand`], which can wait for work still running after the last
//! response ([`ServeCommand::with_drain`], at most [`DRAIN_TIMEOUT`]); crates
//! that own other commands (for example
//! `messenger:consume` or `doctrine:migrations:migrate`) implement
//! [`Command`] and the application registers them the same way.
//! `serve --watch` rebuilds and restarts the server on each change of the
//! project's files (DEV-SFR-83).
//!
//! The crate exports its services to the container: [`Command`] is
//! `#[autoconfigure_tag]`, so every `#[service]` implementing it is tagged
//! `Command`, and the [`Commands`] service holds them all. The `symfony`
//! facade registers them in the console it builds, so an application command
//! needs no registration line.

use std::{
    error::Error,
    ffi::OsString,
    fmt,
    future::Future,
    io::{self, Write},
    net::SocketAddr,
    pin::Pin,
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use axum::Router;
use clap::{Arg, ArgMatches, value_parser};
use symfony_container::{Tagged, autoconfigure_tag, service};
use symfony_server::{ReadinessCheck, serve, shutdown_signal, with_probes};
use tokio::net::TcpListener;

mod watch;

/// Time [`ServeCommand::with_drain`]'s work gets once the server stopped
/// serving, before `serve` returns anyway.
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// What [`ServeCommand::with_drain`] waits for.
pub type DrainFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Time each readiness check gets before `/ready` counts it as failed.
pub const READINESS_TIMEOUT: Duration = Duration::from_secs(3);

/// Error a command returns when it fails.
pub type CommandError = Box<dyn Error + Send + Sync>;

/// The argument parser commands are defined with, so an application needs
/// no `clap` dependency of its own.
pub use clap;

/// Future returned by [`Command::run`].
pub type CommandFuture<'a> = Pin<Box<dyn Future<Output = Result<(), CommandError>> + Send + 'a>>;

/// A subcommand of the application binary. A `#[service]` implementing it
/// is tagged `Command` and registered with no line.
#[autoconfigure_tag]
pub trait Command: Send + Sync {
    /// The clap definition; its name is the subcommand name.
    fn definition(&self) -> clap::Command;

    /// Runs the command with the arguments parsed from [`Command::definition`].
    /// Commands are shared services, so it borrows the command.
    fn run(&self, args: ArgMatches) -> CommandFuture<'_>;
}

/// Every service tagged `Command`, highest priority first.
#[service]
pub struct Commands {
    commands: Tagged<dyn Command>,
}

impl Commands {
    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn Command>> {
        self.commands.iter()
    }
}

/// A command's error. Its text can carry secrets such as a connection
/// string, so the console never prints it and neither `Display` nor `Debug`
/// of [`ConsoleError`] shows it; an application that wants it reads `.0`.
pub struct HiddenError(pub CommandError);

impl fmt::Debug for HiddenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HiddenError(..)")
    }
}

/// Why building or running the [`Application`] failed.
#[derive(Debug, thiserror::Error)]
pub enum ConsoleError {
    /// The arguments did not parse, or help or the version was asked for.
    #[error(transparent)]
    Usage(#[from] clap::Error),
    /// Two registered commands share a name or an alias.
    #[error("a command named \"{0}\" is already registered")]
    DuplicateCommand(String),
    /// Clap matched a name that no registered command has.
    #[error("no registered command is named \"{0}\"")]
    UnknownCommand(String),
    /// The selected command returned an error.
    #[error("command \"{command}\" failed")]
    Failed { command: String, error: HiddenError },
}

/// The application console: one binary, one subcommand per registered command.
pub struct Application {
    name: &'static str,
    commands: Vec<Arc<dyn Command>>,
}

impl Application {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            commands: Vec::new(),
        }
    }

    /// Adds a command; none of its names and aliases may be taken yet.
    pub fn register(mut self, command: Arc<dyn Command>) -> Result<Self, ConsoleError> {
        let taken: Vec<String> = self
            .commands
            .iter()
            .flat_map(|registered| names_and_aliases(&registered.definition()))
            .collect();
        if let Some(name) = names_and_aliases(&command.definition())
            .into_iter()
            .find(|name| taken.contains(name))
        {
            return Err(ConsoleError::DuplicateCommand(name));
        }
        self.commands.push(command);
        Ok(self)
    }

    /// Parses `args` (the binary name first) and runs the selected command.
    pub async fn run<I, T>(self, args: I) -> Result<(), ConsoleError>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        let names: Vec<String> = self
            .commands
            .iter()
            .map(|command| command.definition().get_name().to_owned())
            .collect();
        let mut matches = clap::Command::new(self.name)
            .subcommand_required(true)
            .arg_required_else_help(true)
            .subcommands(self.commands.iter().map(|command| command.definition()))
            .try_get_matches_from(args)?;
        let (name, args) = matches
            .remove_subcommand()
            .expect("clap requires a subcommand");
        let Some(index) = names.iter().position(|registered| *registered == name) else {
            return Err(ConsoleError::UnknownCommand(name));
        };
        self.commands[index]
            .run(args)
            .await
            .map_err(|error| ConsoleError::Failed {
                command: name,
                error: HiddenError(error),
            })
    }

    /// Runs with the process arguments and maps the outcome to an exit code.
    pub async fn run_from_env(self) -> ExitCode {
        match self.run(std::env::args_os()).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(ConsoleError::Usage(error)) => {
                let _ = error.print();
                ExitCode::from(u8::try_from(error.exit_code()).unwrap_or(1))
            }
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        }
    }
}

fn names_and_aliases(definition: &clap::Command) -> Vec<String> {
    std::iter::once(definition.get_name())
        .chain(definition.get_all_aliases())
        .map(str::to_owned)
        .collect()
}

/// `serve`: serves the application router with `/health` and `/ready`
/// until SIGTERM or Ctrl-C, then finishes the requests in flight.
pub struct ServeCommand {
    app: Router,
    drain: Option<Box<dyn Fn() -> DrainFuture + Send + Sync>>,
}

impl ServeCommand {
    /// Puts `/health` and `/ready` in front of `app`; `/ready` runs `checks`
    /// concurrently, each within [`READINESS_TIMEOUT`]. An `app` route for
    /// `GET /health` or `GET /ready` is shadowed by the probe.
    pub fn new(app: Router, checks: Vec<Arc<dyn ReadinessCheck>>) -> Self {
        Self {
            app: with_probes(app, checks, READINESS_TIMEOUT),
            drain: None,
        }
    }

    /// Once the server has stopped and every request in flight is
    /// answered, waits for `drain` (the HTTP kernel's pending
    /// `kernel.terminate` listeners, for example) at most
    /// [`DRAIN_TIMEOUT`] before returning: the runtime would cancel that
    /// work when the command returns.
    pub fn with_drain(mut self, drain: impl Fn() -> DrainFuture + Send + Sync + 'static) -> Self {
        self.drain = Some(Box::new(drain));
        self
    }
}

impl Command for ServeCommand {
    fn definition(&self) -> clap::Command {
        clap::Command::new("serve")
            .about("Serve HTTP until SIGTERM or Ctrl-C")
            .arg(
                Arg::new("listen")
                    .long("listen")
                    .value_name("ADDR")
                    .help("Address to listen on, port 0 picks a free port")
                    .default_value("127.0.0.1:8000")
                    .value_parser(value_parser!(SocketAddr)),
            )
            .arg(
                Arg::new("watch")
                    .long("watch")
                    .help("Rebuild with cargo and restart on each change of src, config, templates, migrations, build.rs or Cargo.toml")
                    .action(clap::ArgAction::SetTrue),
            )
    }

    fn run(&self, args: ArgMatches) -> CommandFuture<'_> {
        Box::pin(async move {
            let shutdown = shutdown_signal()?;
            let addr = *args
                .get_one::<SocketAddr>("listen")
                .expect("listen has a default");
            if args.get_flag("watch") {
                return watch::watch(addr, shutdown).await;
            }
            let listener = TcpListener::bind(addr).await?;
            // A closed stdout must not stop the server: the line is a courtesy.
            let _ = writeln!(
                io::stdout(),
                "Listening on http://{}",
                listener.local_addr()?
            );
            serve(listener, self.app.clone(), shutdown).await?;
            if let Some(drain) = &self.drain
                && tokio::time::timeout(DRAIN_TIMEOUT, drain()).await.is_err()
            {
                let _ = writeln!(
                    io::stderr(),
                    "shutdown: work still running after {}s was cancelled",
                    DRAIN_TIMEOUT.as_secs()
                );
            }
            Ok(())
        })
    }
}
