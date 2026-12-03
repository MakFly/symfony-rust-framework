//! An application that depends on `symfony` alone.

use std::sync::Arc;
use std::time::UNIX_EPOCH;

use symfony::axum::extract::State;
use symfony::clock::Clock;
use symfony::console::{Command, CommandFuture, clap};
use symfony::container::service;
use symfony::routing::{Routes, route, routes};

include!(concat!(env!("OUT_DIR"), "/container.rs"));

/// Every component is a module of `symfony`.
#[allow(unused_imports)]
use symfony::{
    clock as _, config as _, console as _, container as _, error as _, http_kernel as _, log as _,
    routing as _, server as _, test as _,
};

/// Tells the time through the framework's clock.
#[service]
pub struct Greeter {
    clock: Arc<dyn Clock>,
}

impl Greeter {
    /// Seconds since the Unix epoch.
    pub fn seconds(&self) -> u64 {
        self.clock
            .now()
            .duration_since(UNIX_EPOCH)
            .expect("after the epoch")
            .as_secs()
    }
}

// The log channels of the application (`config/packages/monolog.rs` in the
// skeleton).
symfony::log::channels!("mailer");

/// Logs on the `mailer` channel, as `#[WithMonologChannel('mailer')]` does.
#[service]
pub struct Mailer {
    #[autowire(channel = "mailer")]
    logger: symfony::log::Logger,
}

impl Mailer {
    pub fn send(&self) {
        symfony::log::info!(self.logger, "mail sent");
    }
}

/// `app:greet`, registered by autoconfiguration.
#[service]
pub struct GreetCommand {
    greeter: Arc<Greeter>,
}

impl Command for GreetCommand {
    fn definition(&self) -> clap::Command {
        clap::Command::new("app:greet").about("Greets with the time")
    }

    fn run(&self, _: clap::ArgMatches) -> CommandFuture<'_> {
        Box::pin(async move {
            println!("Hello at {}", self.greeter.seconds());
            Ok(())
        })
    }
}

#[route(GET, "/now", name = "now")]
pub async fn now(State(container): State<Arc<Container>>) -> String {
    tracing::debug!("telling the time");
    container.get::<Greeter>().seconds().to_string()
}

#[route(GET, "/fail", name = "fail")]
pub async fn fail() -> Result<String, symfony::error::Error> {
    tracing::debug!("connecting to the database");
    Err(std::io::Error::other("the database rejected the password").into())
}

/// Attributes written with their full path through the facade.
#[symfony::routing::route_prefix("/api")]
pub mod api {
    #[symfony::routing::route(GET, "/ping", name = "api_ping")]
    pub async fn ping() -> &'static str {
        "pong"
    }
}

pub fn routes() -> Routes<Arc<Container>> {
    routes![now, fail, api::ping]
}
