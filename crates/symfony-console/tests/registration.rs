use std::sync::Arc;

use clap::ArgMatches;
use symfony_console::{Application, Command, CommandFuture, ConsoleError};

struct Named(clap::Command);

impl Command for Named {
    fn definition(&self) -> clap::Command {
        self.0.clone()
    }

    fn run(&self, _: ArgMatches) -> CommandFuture<'_> {
        Box::pin(async { Ok(()) })
    }
}

fn named(name: &'static str) -> Arc<Named> {
    Arc::new(Named(clap::Command::new(name)))
}

#[test]
fn registering_a_taken_command_name_is_an_error() {
    let error = Application::new("app")
        .register(named("app:sync"))
        .unwrap()
        .register(named("app:sync"))
        .err()
        .unwrap();

    assert!(
        matches!(&error, ConsoleError::DuplicateCommand(name) if name == "app:sync"),
        "{error:?}"
    );
}

#[test]
fn registering_a_name_taken_by_an_alias_is_an_error() {
    let error = Application::new("app")
        .register(Arc::new(Named(
            clap::Command::new("app:sync").alias("sync"),
        )))
        .unwrap()
        .register(named("sync"))
        .err()
        .unwrap();

    assert!(
        matches!(&error, ConsoleError::DuplicateCommand(name) if name == "sync"),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_command_renamed_by_clap_is_an_error_not_a_panic() {
    let renamed = clap::Command::new("app:old").defer(|command| command.name("app:new"));
    let application = Application::new("app")
        .register(Arc::new(Named(renamed)))
        .unwrap();

    let outcome = application.run(["app", "app:old"]).await;

    assert!(
        matches!(&outcome, Err(ConsoleError::UnknownCommand(name)) if name == "app:new"),
        "{outcome:?}"
    );
}
