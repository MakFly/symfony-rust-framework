//! The single application binary and its subcommands (US-11.3, DEV-SFR-65).
//!
//! The application's `main` builds an [`Application`], registers its
//! commands and calls [`Application::run_from_env`]. `serve` comes from
//! [`ServeCommand`]; crates that own other commands (for example
//! `messenger:consume` or `doctrine:migrations:migrate`) implement
//! [`Command`] and the application registers them the same way.

use std::{
    error::Error, ffi::OsString, future::Future, net::SocketAddr, pin::Pin, process::ExitCode,
    sync::Arc,
};

use axum::Router;
use clap::{Arg, ArgMatches, value_parser};
use symfony_server::{ReadinessCheck, probes, serve, shutdown_signal};
use tokio::net::TcpListener;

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

/// Why [`Application::run`] failed.
#[derive(Debug, thiserror::Error)]
pub enum ConsoleError {
    /// The arguments did not parse, or help or the version was asked for.
    #[error(transparent)]
    Usage(#[from] clap::Error),
    /// The selected command returned an error.
    #[error("command \"{command}\" failed: {error}")]
    Failed {
        command: String,
        error: CommandError,
    },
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

    pub fn register(mut self, command: impl Command + 'static) -> Self {
        self.commands.push(Box::new(command));
        self
    }

    /// Parses `args` (the binary name first) and runs the selected command.
    pub async fn run<I, T>(self, args: I) -> Result<(), ConsoleError>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        let definitions: Vec<clap::Command> = self
            .commands
            .iter()
            .map(|command| command.definition())
            .collect();
        let names: Vec<String> = definitions
            .iter()
            .map(|definition| definition.get_name().to_owned())
            .collect();
        let mut matches = clap::Command::new(self.name)
            .subcommand_required(true)
            .arg_required_else_help(true)
            .subcommands(definitions)
            .try_get_matches_from(args)?;
        let (name, args) = matches
            .remove_subcommand()
            .expect("clap requires a subcommand");
        let index = names
            .iter()
            .position(|registered| *registered == name)
            .expect("clap only matches registered subcommands");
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
                error,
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

/// `serve`: serves the application router with `/health` and `/ready`
/// until SIGTERM or Ctrl-C, then finishes the requests in flight.
pub struct ServeCommand {
    app: Router,
    checks: Vec<Arc<dyn ReadinessCheck>>,
}

impl ServeCommand {
    pub fn new(app: Router) -> Self {
        Self {
            app,
            checks: Vec::new(),
        }
    }

    /// Adds a check that `/ready` runs.
    pub fn readiness_check(mut self, check: Arc<dyn ReadinessCheck>) -> Self {
        self.checks.push(check);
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
                    .help("Address to listen on")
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
            serve(listener, self.app.merge(probes(self.checks)), shutdown).await?;
            Ok(())
        })
    }
}
