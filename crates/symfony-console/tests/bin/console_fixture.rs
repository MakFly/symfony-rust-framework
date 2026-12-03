//! Application binary for `tests/single_binary.rs`: `serve` with a database
//! readiness check that always fails, and `app:fail`, a command that fails.
//! Both errors carry a fake secret the tests look for. The app's own
//! `/health` route is shadowed by the probe.

use std::{process::ExitCode, sync::Arc};

use axum::{Router, routing::get};
use clap::ArgMatches;
use symfony_console::{Application, Command, CommandFuture, ServeCommand};
use symfony_server::{CheckFuture, ReadinessCheck};

struct DownDatabase;

impl ReadinessCheck for DownDatabase {
    fn name(&self) -> &str {
        "database"
    }

    fn check(&self) -> CheckFuture<'_> {
        Box::pin(async { Err("postgres://app:s3cr3t@db refused".into()) })
    }
}

struct FailCommand;

impl Command for FailCommand {
    fn definition(&self) -> clap::Command {
        clap::Command::new("app:fail")
    }

    fn run(self: Box<Self>, _: ArgMatches) -> CommandFuture {
        Box::pin(async { Err("postgres://app:s3cr3t@db refused".into()) })
    }
}

fn main() -> ExitCode {
    let app = Router::new()
        .route("/", get(|| async { "home" }))
        .route("/health", get(|| async { "app health" }));
    let application = Application::new("app")
        .register(ServeCommand::new(app, vec![Arc::new(DownDatabase)]))
        .unwrap()
        .register(FailCommand)
        .unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(application.run_from_env())
}
