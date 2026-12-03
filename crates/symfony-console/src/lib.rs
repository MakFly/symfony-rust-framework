//! The single application binary and its subcommands (US-11.3, DEV-SFR-65).
//!
//! The application's `main` builds an [`Application`], registers its
//! commands and calls [`Application::run_from_env`]. `serve` comes from
//! [`ServeCommand`]; crates that own other commands (for example
//! `messenger:consume` or `doctrine:migrations:migrate`) implement
//! [`Command`] and the application registers them the same way.

use std::{
    error::Error, ffi::OsString, fmt, future::Future, net::SocketAddr, pin::Pin, process::ExitCode,
    sync::Arc, time::Duration,
};

use axum::Router;
use clap::{Arg, ArgMatches, value_parser};
use symfony_server::{ReadinessCheck, serve, shutdown_signal, with_probes};
use tokio::net::TcpListener;

/// Time each readiness check gets before `/ready` counts it as failed.
pub const READINESS_TIMEOUT: Duration = Duration::from_secs(3);

/// Error a command returns when it fails.
pub type CommandError = Box<dyn Error + Send + Sync>;

/// Future returned by [`Command::run`].
pub type CommandFuture = Pin<Box<dyn Future<Output = Result<(), CommandError>> + Send>>;

/// A subcommand of the application binary.
pub trait Command: Send + Sync {
    /// The clap definition; its name is the subcommand name.
    fn definition(&self) -> clap::Command;

    /// Runs the command with the arguments parsed from [`Command::definition`].
    /// A process runs one command, so it consumes the command.
    fn run(self: Box<Self>, args: ArgMatches) -> CommandFuture;
}

/// A command's error. Its text can carry secrets such as a connection
/// string, so neither `Display` nor `Debug` of [`ConsoleError`] shows it;
/// [`Application::run_from_env`] prints it only when `APP_DEBUG` is `1` or
/// `true`.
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
    /// Two registered commands have the same name.
    #[error("a command named \"{0}\" is already registered")]
    DuplicateCommand(String),
    /// Clap matched a name that no registered command has.
    #[error("no registered command is named \"{0}\"")]
    UnknownCommand(String),
    /// The selected command returned an error.
    #[error("command \"{command}\" failed (set APP_DEBUG=1 to show the error)")]
    Failed { command: String, error: HiddenError },
}

/// The application console: one binary, one subcommand per registered command.
pub struct Application {
    name: &'static str,
    commands: Vec<Box<dyn Command>>,
}

impl Application {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            commands: Vec::new(),
        }
    }

    /// Adds a command; its name must not be taken yet.
    pub fn register(mut self, command: impl Command + 'static) -> Result<Self, ConsoleError> {
        let name = command.definition().get_name().to_owned();
        if self.names().any(|registered| registered == name) {
            return Err(ConsoleError::DuplicateCommand(name));
        }
        self.commands.push(Box::new(command));
        Ok(self)
    }

    fn names(&self) -> impl Iterator<Item = String> {
        self.commands
            .iter()
            .map(|command| command.definition().get_name().to_owned())
    }

    /// Parses `args` (the binary name first) and runs the selected command.
    pub async fn run<I, T>(self, args: I) -> Result<(), ConsoleError>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        let names: Vec<String> = self.names().collect();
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
        let command = self
            .commands
            .into_iter()
            .nth(index)
            .expect("index is in range");
        command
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
                let debug = std::env::var("APP_DEBUG");
                if let (Ok("1" | "true"), ConsoleError::Failed { error, .. }) =
                    (debug.as_deref(), &error)
                {
                    eprintln!("{}", error.0);
                }
                ExitCode::FAILURE
            }
        }
    }
}

/// `serve`: serves the application router with `/health` and `/ready`
/// until SIGTERM or Ctrl-C, then finishes the requests in flight.
pub struct ServeCommand {
    app: Router,
}

impl ServeCommand {
    /// Puts `/health` and `/ready` in front of `app`; `/ready` runs `checks`
    /// concurrently, each within [`READINESS_TIMEOUT`]. An `app` route for
    /// `GET /health` or `GET /ready` is shadowed by the probe.
    pub fn new(app: Router, checks: Vec<Arc<dyn ReadinessCheck>>) -> Self {
        Self {
            app: with_probes(app, checks, READINESS_TIMEOUT),
        }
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
    }

    fn run(self: Box<Self>, args: ArgMatches) -> CommandFuture {
        Box::pin(async move {
            let shutdown = shutdown_signal()?;
            let addr = *args
                .get_one::<SocketAddr>("listen")
                .expect("listen has a default");
            let listener = TcpListener::bind(addr).await?;
            println!("Listening on http://{}", listener.local_addr()?);
            serve(listener, self.app, shutdown).await?;
            Ok(())
        })
    }
}
