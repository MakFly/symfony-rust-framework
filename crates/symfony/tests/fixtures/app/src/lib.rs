//! An application that depends on `symfony` alone.

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use symfony::axum::Extension;
use symfony::axum::extract::State;
use symfony::clock::Clock;
use symfony::console::{Command, CommandFuture, clap};
use symfony::container::service;
use symfony::http_kernel::StopwatchToken;
use symfony::routing::{Routes, route, routes};
use symfony::stopwatch::Stopwatch;

include!(concat!(env!("OUT_DIR"), "/container.rs"));

/// Every component is a module of `symfony`.
#[allow(unused_imports)]
use symfony::{
    clock as _, config as _, console as _, container as _, error as _, http_kernel as _, log as _,
    routing as _, server as _, stopwatch as _, test as _,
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

// The log channels of the application (`config/packages/monolog.rs` at the
// repository root).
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

/// Times its work with the framework's stopwatch.
#[service]
pub struct Timed {
    stopwatch: Arc<Stopwatch>,
    clock: Arc<dyn Clock>,
}

impl Timed {
    pub fn stopwatch(&self) -> &Arc<Stopwatch> {
        &self.stopwatch
    }
}

/// Works 7 ms of the container's clock under the stopwatch event `work`.
/// Answers the request's stopwatch token (`none` outside debug mode), then
/// the events of the current section as `name:milliseconds`.
#[route(GET, "/timed", name = "timed")]
pub async fn timed(
    State(container): State<Arc<Container>>,
    token: Option<Extension<StopwatchToken>>,
) -> String {
    let timed = container.get::<Timed>();
    timed.stopwatch.start("work", "app");
    timed.clock.sleep(Duration::from_millis(7)).await;
    timed.stopwatch.stop("work").expect("started above");
    let token = token.map_or_else(|| "none".to_owned(), |Extension(token)| token.as_str().to_owned());
    let names = ["__section__", "kernel.request", "kernel.controller", "controller", "work"];
    let events: Vec<_> = names
        .into_iter()
        .filter_map(|name| {
            let event = timed.stopwatch.get_event(name).ok()?;
            Some(format!("{name}:{}", event.duration().as_millis()))
        })
        .collect();
    format!("{token}\n{}", events.join(","))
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
    routes![now, timed, fail, api::ping]
}
